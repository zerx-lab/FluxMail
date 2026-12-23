//! Shared message-scoped attachment preview, inspection and export. Previews and
//! single files belong to the page owner, not a transient result row, menu, or
//! preview stage; a batch belongs to the store and outlives the page.

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
};

use fluxmail_proto::{
    Attachment, AttachmentAction, AttachmentLocation, AttachmentRef, AttachmentSecurityReport,
    Command, MessageId, PartId, Query, Response,
};
use nsh_core::{
    cache_dir,
    element::{blocking, open_path, pick_paths, pick_save_path},
    file_dialog::{OpenDialog, SaveDialog},
    prelude::*,
};

use crate::{
    attachment_preview::{
        ArchiveFormat, AttachmentFormat, FetchStrategy, ParsedPreview, classify_format,
        extract_archive_entry, parse_attachment_preview, parse_zip_central_directory_from_tail,
        plan_fetch_strategy,
    },
    attachment_security::{
        PolicyDecision, evaluate_action, inspect_attachment_bytes, inspect_attachment_metadata,
    },
    extensions::{
        AttachmentInspectionInput, AttachmentViewerContext, Extensions, ensure_extensions,
    },
    mail_security::{format_file_size, sanitize_filename},
    nav::{Nav, ensure_nav},
    store::{Message, Store, use_store, write_file},
    ui::{
        self,
        reader::{self as styled, PreviewSnapshot, PreviewStage},
    },
};

#[derive(Clone, Debug, PartialEq, Eq)]
enum PreviewRequest {
    Automatic,
    Full,
    Entry(String),
}

enum PreviewCommand {
    Select(usize),
    Previous,
    Next,
    Full,
    Entry(String),
    BackToArchive,
    Retry,
}

#[derive(Clone, PartialEq)]
struct AttachmentPreviewState {
    message: MessageId,
    generation: Option<u64>,
    attachments: Rc<[Attachment]>,
    index: usize,
    request: PreviewRequest,
    extracted: Option<AttachmentData>,
    can_load_full: bool,
    security: AttachmentSecurityReport,
    stage: Rc<PreviewStage>,
    request_seq: u64,
}

impl AttachmentPreviewState {
    fn active_attachment(&self) -> Option<&Attachment> {
        self.attachments.get(self.index)
    }

    fn active_file(&self) -> Option<AttachmentSource> {
        match self.request {
            PreviewRequest::Entry(_) => self.extracted.clone().map(AttachmentSource::Entry),
            _ => Some(AttachmentSource::Part(self.active_attachment()?.clone())),
        }
    }

    fn navigate(&self, command: PreviewCommand) -> Option<(usize, PreviewRequest)> {
        let next = match command {
            PreviewCommand::Select(index) => (index, PreviewRequest::Automatic),
            PreviewCommand::Previous => (self.index.checked_sub(1)?, PreviewRequest::Automatic),
            PreviewCommand::Next => (self.index + 1, PreviewRequest::Automatic),
            PreviewCommand::Full => (self.index, PreviewRequest::Full),
            PreviewCommand::Entry(path) => (self.index, PreviewRequest::Entry(path)),
            PreviewCommand::BackToArchive => (self.index, PreviewRequest::Automatic),
            PreviewCommand::Retry => (self.index, self.request.clone()),
        };
        (next.0 < self.attachments.len()).then_some(next)
    }
}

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

/// A file of a batch, with its bytes where the page had them already.
struct BatchFile {
    message: MessageId,
    generation: Option<u64>,
    attachment: Attachment,
    cached: Option<(u64, Arc<Vec<u8>>)>,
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

#[derive(Clone, Copy)]
pub(crate) struct AttachmentActions {
    store: Store,
    generation: Option<u64>,
    extensions: Extensions,
    original: Option<Nav>,
    /// The files being saved or opened one by one.
    busy: Signal<HashSet<(MessageId, PartId)>>,
    preview: Signal<Option<AttachmentPreviewState>>,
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

    fn create(store: Store, original: Option<Nav>, message: Option<MessageId>) -> Self {
        let cache = stored(PartCache {
            message,
            ..PartCache::default()
        });
        Self {
            store,
            extensions: ensure_extensions(),
            original,
            generation: None,
            busy: signal(HashSet::new()),
            preview: signal(None),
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

    fn for_preview(self) -> Self {
        let generation = self
            .preview
            .with_untracked(|p| p.as_ref().and_then(|p| p.generation));
        Self { generation, ..self }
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

    /// Whether the preview is open (tracked).
    pub(crate) fn previewing(self) -> bool {
        self.preview.with(Option::is_some)
    }

    fn preview_busy(self) -> bool {
        self.preview.with(|preview| {
            preview.as_ref().is_some_and(|state| {
                let part = match &state.extracted {
                    Some(entry) => Some(&entry.attachment.part),
                    None => state.active_attachment().map(|file| &file.part),
                };
                part.is_some_and(|part| self.busy(state.message, part))
            })
        })
    }

    /// Printing outlives the page owner. Take the stamped snapshot now and
    /// check the stamp asynchronously before including an image.
    pub(crate) fn cached(self, message: MessageId, part: &PartId) -> Option<(u64, Arc<Vec<u8>>)> {
        self.cache.with(|cache| cache.snapshot(message, part))
    }

    async fn bind(self, message: MessageId) -> Result<Self, Message> {
        if self.original.is_some() {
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
            .with(|cache| cache.get(message, generation, part))
    }

    pub(crate) async fn fetch(
        self,
        message: MessageId,
        part: PartId,
    ) -> Result<Arc<Vec<u8>>, Message> {
        self.bind(message).await?.full(message, part).await
    }

    async fn full(self, message: MessageId, part: PartId) -> Result<Arc<Vec<u8>>, Message> {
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
                .with(|cache| cache.insert(message, generation, part, &bytes));
        }
        self.store.attachments_fetched();
        Ok(bytes)
    }

    pub(crate) fn preview(self, message: MessageId, files: Rc<[Attachment]>, index: usize) {
        self.cache.with(|cache| cache.select(Some(message)));
        open_preview(self, message, files, index, PreviewRequest::Automatic);
    }

    pub(crate) fn close(self) {
        self.preview.set(None);
        if self.original.is_some() {
            self.cache.with(|cache| cache.select(None));
        }
    }

    pub(crate) fn modal(
        self,
        can_save_group: impl Fn(MessageId, usize) -> bool + Copy + 'static,
    ) -> impl IntoElement {
        let preview = self.preview;
        when(
            move || preview.with(Option::is_some),
            move || {
                let navigate = move |command| {
                    let next = preview.with_untracked(|cur| {
                        let state = cur.as_ref()?;
                        let (index, request) = state.navigate(command)?;
                        Some((state.message, Rc::clone(&state.attachments), index, request))
                    });
                    if let Some((id, list, index, request)) = next {
                        open_preview(self.for_preview(), id, list, index, request);
                    }
                };
                let active_file = move || {
                    preview.with_untracked(|cur| {
                        let state = cur.as_ref()?;
                        Some((state.message, state.active_file()?))
                    })
                };
                let group = move || {
                    preview.with_untracked(|cur| {
                        let state = cur.as_ref()?;
                        Some((state.message, Rc::clone(&state.attachments)))
                    })
                };
                let names: Vec<SharedString> = group()
                    .and_then(|(_, files)| {
                        (files.len() > 1).then(|| {
                            files
                                .iter()
                                .map(attachment_filename)
                                .map(SharedString::from)
                                .collect()
                        })
                    })
                    .unwrap_or_default();
                styled::attachment_preview_modal(
                    move || {
                        preview
                            .with(|current| {
                                current.as_ref().and_then(|state| {
                                    let att = state.active_attachment()?;
                                    let safe = sanitize_filename(
                                        att.name.as_deref(),
                                        &nsh_core::t!("mail.reader.attachment_unnamed"),
                                    );
                                    let displayed = state
                                        .extracted
                                        .as_ref()
                                        .map_or(att, |file| &file.attachment);
                                    Some(PreviewSnapshot {
                                        name: SharedString::from(safe.name),
                                        size_text: format_file_size(displayed.size).into(),
                                        location: displayed.location,
                                        index: state.index,
                                        total: state.attachments.len(),
                                        archive_entry: match &state.request {
                                            PreviewRequest::Entry(path) => {
                                                Some(path.clone().into())
                                            }
                                            _ => None,
                                        },
                                        entry_ready: state.extracted.is_some(),
                                        can_load_full: state.can_load_full,
                                        security: state.security.clone(),
                                        stage: Rc::clone(&state.stage),
                                    })
                                })
                            })
                            .unwrap_or_else(|| PreviewSnapshot {
                                name: SharedString::default(),
                                size_text: SharedString::default(),
                                location: AttachmentLocation::Remote,
                                index: 0,
                                total: 1,
                                archive_entry: None,
                                entry_ready: false,
                                can_load_full: false,
                                security: AttachmentSecurityReport::default(),
                                stage: Rc::new(PreviewStage::Loading),
                            })
                    },
                    move || navigate(PreviewCommand::Previous),
                    move || navigate(PreviewCommand::Next),
                    move || navigate(PreviewCommand::Full),
                    move |path| navigate(PreviewCommand::Entry(path)),
                    move || navigate(PreviewCommand::BackToArchive),
                    move || navigate(PreviewCommand::Retry),
                    styled::can_open_files().then_some(move || {
                        if let Some((id, file)) = active_file() {
                            self.for_preview().open_external(id, file);
                        }
                    }),
                    styled::can_save_files().then_some(move || {
                        if let Some((id, file)) = active_file() {
                            self.for_preview().save_single(id, file);
                        }
                    }),
                    names,
                    move |index| navigate(PreviewCommand::Select(index)),
                    self.original.map(|nav| {
                        move || {
                            if let Some((id, _)) = group() {
                                self.close();
                                nav.open_attachment_message(id);
                            }
                        }
                    }),
                    (styled::can_save_files()
                        && group().is_some_and(|(id, files)| can_save_group(id, files.len())))
                    .then_some(move || {
                        if let Some((id, files)) = group() {
                            self.for_preview().save_group(id, &files);
                        }
                    }),
                    move || self.preview_busy(),
                    move || self.saving_batch(),
                    move || self.close(),
                )
            },
        )
    }

    /// Runs `action` on one file. Others go on beside it.
    fn run(
        self,
        message: MessageId,
        part: PartId,
        action: impl Future<Output = Result<(), Message>> + 'static,
    ) {
        if untracked(|| self.busy(message, &part)) {
            return;
        }
        let file = (message, part);
        self.busy.update(|busy| {
            busy.insert(file.clone());
        });
        self.owner.run(|| {
            spawn(async move {
                if let Err(error) = action.await {
                    self.store.report("notifications.attachment", error);
                }
                self.busy.update(|busy| {
                    busy.remove(&file);
                });
            });
        });
    }

    async fn bind_source(
        self,
        message: MessageId,
        source: &AttachmentSource,
    ) -> Result<Self, Message> {
        match source {
            AttachmentSource::Part(_) => self.bind(message).await,
            // The entry is already extracted and does not name a MIME part.
            AttachmentSource::Entry(_) => Ok(self),
        }
    }

    async fn load(
        self,
        message: MessageId,
        source: AttachmentSource,
    ) -> Result<AttachmentData, Message> {
        match source {
            AttachmentSource::Entry(data) => Ok(data),
            AttachmentSource::Part(attachment) => {
                let bytes = self.full(message, attachment.part.clone()).await?;
                Ok(AttachmentData {
                    source: history_source(message, self.generation, &attachment),
                    attachment,
                    bytes,
                })
            }
        }
    }

    pub(crate) fn save(self, message: MessageId, attachment: Attachment) {
        self.save_single(message, AttachmentSource::Part(attachment));
    }

    fn save_single(self, message: MessageId, source: AttachmentSource) {
        if !styled::can_save_files() {
            return;
        }
        let part = source.attachment().part.clone();
        self.run(message, part, async move {
            // Bind the original before the system dialog can outlive its source.
            let actions = self.bind_source(message, &source).await?;
            let name = attachment_filename(source.attachment());
            let Some(dest) = pick_save_path(SaveDialog::new().file_name(&name))
                .await
                .map_err(Message::Unavailable)?
            else {
                return Ok(());
            };
            let data = actions.load(message, source).await?;
            match policy(self.extensions, message, &data, AttachmentAction::Save).await? {
                PolicyDecision::Deny => {
                    return Err(Message::Label(
                        "mail.reader.attachment_security_blocked_save",
                    ));
                }
                PolicyDecision::Confirm if !confirm_save(&name, 1).await? => return Ok(()),
                _ => {}
            }
            let saved_name = dest
                .file_name()
                .and_then(|n| n.to_str())
                .map_or(name, str::to_owned);
            // The system dialog already asked about replacing a file there.
            blocking(move || write_file(&dest, &data.bytes))
                .await
                .map_err(|e| Message::Internal(e.to_string()))??;
            record_use(self.store, data.source);
            self.store.notifications().done(nsh_core::t!(
                "mail.reader.attachment_saved",
                name = saved_name
            ));
            Ok(())
        });
    }

    fn open_external(self, message: MessageId, source: AttachmentSource) {
        if !styled::can_open_files() {
            return;
        }
        let part = source.attachment().part.clone();
        self.run(message, part, async move {
            let actions = self.bind_source(message, &source).await?;
            let data = actions.load(message, source).await?;
            match policy(
                self.extensions,
                message,
                &data,
                AttachmentAction::OpenExternal,
            )
            .await?
            {
                PolicyDecision::Deny => {
                    return Err(Message::Label(
                        "mail.reader.attachment_security_blocked_open",
                    ));
                }
                PolicyDecision::Confirm => {
                    if !ui::confirm_destructive(
                        nsh_core::t!("mail.reader.attachment_security_confirm_title"),
                        "mail.reader.attachment_security_confirm_body",
                        "mail.reader.attachment_security_confirm_action",
                    )
                    .await?
                    {
                        return Ok(());
                    }
                }
                PolicyDecision::Allow | PolicyDecision::Warn => {}
            }
            let file_name = attachment_filename(&data.attachment);
            let path = blocking(move || {
                let dir = std::env::temp_dir()
                    .join("fluxmail-attachments")
                    .join(format!("msg-{}", message.get()));
                std::fs::create_dir_all(&dir)?;
                write_unique(&dir, &file_name, &data.bytes)
            })
            .await
            .map_err(|e| Message::Internal(e.to_string()))?
            .map_err(|e| Message::Unavailable(e.to_string()))?;
            open_path(path).await.map_err(Message::Unavailable)
        });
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

async fn policy(
    extensions: Extensions,
    message: MessageId,
    data: &AttachmentData,
    action: AttachmentAction,
) -> Result<PolicyDecision, Message> {
    let report = data.inspect(extensions, message, action, false).await?;
    Ok(evaluate_action(&report, action))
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

fn attachment_filename(attachment: &Attachment) -> String {
    sanitize_filename(
        attachment.name.as_deref(),
        &nsh_core::t!("mail.reader.attachment_unnamed"),
    )
    .name
}

async fn confirm_save(name: &str, count: usize) -> Result<bool, Message> {
    let title = if count == 1 {
        nsh_core::t!("mail.reader.attachment_security_save_title", name = name)
    } else {
        nsh_core::t!("mail.reader.attachment_security_save_many", count = count)
    };
    ui::confirm_destructive(
        title,
        "mail.reader.attachment_security_save_body",
        "mail.reader.attachment_security_save_action",
    )
    .await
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

/// Reserve the name atomically. A collision must never replace another file
/// (including one already counted as saved).
fn write_unique(dir: &Path, name: &str, bytes: &[u8]) -> std::io::Result<PathBuf> {
    use std::io::Write;

    // Neither a path prefix nor a Windows alternate data stream is a file
    // in the chosen directory. Validate here as well as sanitizing MIME names.
    if Path::new(name).file_name() != Some(std::ffi::OsStr::new(name))
        || (cfg!(windows) && name.contains(':'))
    {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }

    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() && !e.is_empty() => (s, Some(e)),
        _ => (name, None),
    };
    let mut path = dir.join(name);
    for index in 1_u32..=u32::MAX {
        match std::fs::File::create_new(&path) {
            Ok(mut file) => {
                if let Err(error) = file.write_all(bytes) {
                    drop(file);
                    if let Err(cleanup) = std::fs::remove_file(&path) {
                        log::warn!("Failed to remove incomplete attachment: {cleanup}");
                    }
                    return Err(error);
                }
                return Ok(path);
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                path.set_file_name(match ext {
                    Some(ext) => format!("{stem} ({index}).{ext}"),
                    None => format!("{stem} ({index})"),
                });
            }
            Err(error) => return Err(error),
        }
    }
    Err(std::io::ErrorKind::AlreadyExists.into())
}

// Closing the modal clears its state but not the message owner's in-flight
// tasks. Reopening must never let an older result supply the active bytes.
fn next_preview_request() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

fn open_preview(
    actions: AttachmentActions,
    message: MessageId,
    attachments: Rc<[Attachment]>,
    index: usize,
    request: PreviewRequest,
) {
    let Some(attachment) = attachments.get(index).cloned() else {
        return;
    };
    let seq = next_preview_request();
    let strategy = plan_fetch_strategy(&attachment, request == PreviewRequest::Full);
    let metadata_only =
        strategy == FetchStrategy::MetadataOnly && !matches!(request, PreviewRequest::Entry(_));
    let stage = if metadata_only {
        PreviewStage::Parsed(Box::new(
            crate::attachment_preview::ParsedPreview::Unsupported {
                mime: attachment.mime_type.clone(),
            },
        ))
    } else {
        PreviewStage::Loading
    };
    // Never pair the old document with the new message's title or actions.
    actions.preview.set(Some(AttachmentPreviewState {
        message,
        generation: actions.generation,
        attachments,
        index,
        request: request.clone(),
        extracted: None,
        can_load_full: false,
        security: inspect_attachment_metadata(&attachment),
        stage: Rc::new(stage),
        request_seq: seq,
    }));
    if metadata_only {
        return;
    }
    let job = PreviewJob {
        actions,
        message,
        seq,
    };
    actions.owner.run(|| {
        spawn(async move {
            if let Err(error) = job.load(attachment, strategy, request).await
                && job.current()
            {
                actions.store.report("notifications.attachment", error);
                job.update(|state| state.stage = Rc::new(PreviewStage::Failed));
            }
        });
    });
}

#[derive(Clone, Copy)]
struct PreviewJob {
    actions: AttachmentActions,
    message: MessageId,
    seq: u64,
}

impl PreviewJob {
    fn current(self) -> bool {
        self.actions.owner.is_live()
            && self.actions.preview.with_untracked(|current| {
                current
                    .as_ref()
                    .is_some_and(|state| state.request_seq == self.seq)
            })
    }

    fn update(self, f: impl FnOnce(&mut AttachmentPreviewState)) {
        if self.current() {
            self.actions.preview.update(|current| {
                if let Some(state) = current {
                    f(state);
                }
            });
        }
    }

    async fn load(
        self,
        attachment: Attachment,
        strategy: FetchStrategy,
        request: PreviewRequest,
    ) -> Result<(), Message> {
        let message = self.message;
        let actions = self.actions.bind(message).await?;
        if !self.current() {
            return Ok(());
        }
        let store = actions.store;
        self.update(|state| state.generation = actions.generation);
        let protected = attachment.part.0.starts_with("secure:");
        let mut partial = false;
        let mut tail = false;
        let cached = actions.cached_part(message, &attachment.part);
        let bytes = match (cached, strategy) {
            (Some(bytes), _) => bytes,
            (_, FetchStrategy::PrefixRange(limit))
                if !matches!(request, PreviewRequest::Entry(_)) =>
            {
                let bytes = store
                    .attachment(
                        message,
                        attachment.part.clone(),
                        actions.generation,
                        Some((0, limit)),
                    )
                    .await?;
                store.attachments_fetched();
                partial = u64::try_from(bytes.len()).unwrap_or(0) < attachment.size;
                Arc::new(bytes)
            }
            (_, FetchStrategy::ZipTailRange(window))
                if !matches!(request, PreviewRequest::Entry(_)) =>
            {
                let offset = attachment.size.saturating_sub(window);
                match store
                    .attachment(
                        message,
                        attachment.part.clone(),
                        actions.generation,
                        Some((offset, window)),
                    )
                    .await
                {
                    Ok(bytes) => {
                        store.attachments_fetched();
                        tail = true;
                        partial = true;
                        Arc::new(bytes)
                    }
                    Err(_) => actions.full(message, attachment.part.clone()).await?,
                }
            }
            _ => actions.full(message, attachment.part.clone()).await?,
        };
        let mut data = AttachmentData {
            source: history_source(message, actions.generation, &attachment),
            attachment,
            bytes,
        };
        // Tail metadata, full archives and extracted entries all pass through
        // the same policy, including extension security inspectors.
        let Some(mut report) = self.inspect(&data, partial).await? else {
            return Ok(());
        };
        if tail {
            if let Some(parsed) =
                parse_zip_central_directory_from_tail(&data.bytes, data.attachment.size)
            {
                self.parsed(parsed, report, true, data.source);
                return Ok(());
            }
            data.bytes = actions.full(message, data.attachment.part.clone()).await?;
            partial = false;
            let Some(full) = self.inspect(&data, false).await? else {
                return Ok(());
            };
            report = full;
        }
        if let PreviewRequest::Entry(path) = request {
            data = extract_entry(data, path).await?;
            self.update(|state| state.extracted = Some(data.clone()));
            let Some(entry) = self.inspect(&data, false).await? else {
                return Ok(());
            };
            report = entry;
        }
        self.render(
            data,
            report,
            partial,
            (!protected).then(cache_dir).flatten(),
        )
        .await;
        Ok(())
    }

    async fn inspect(
        self,
        data: &AttachmentData,
        partial: bool,
    ) -> Result<Option<AttachmentSecurityReport>, Message> {
        if !self.current() {
            return Ok(None);
        }
        let report = data
            .inspect(
                self.actions.extensions,
                self.message,
                AttachmentAction::Preview,
                partial,
            )
            .await?;
        if !self.current() {
            return Ok(None);
        }
        if evaluate_action(&report, AttachmentAction::Preview) != PolicyDecision::Deny {
            return Ok(Some(report));
        }
        let reason = report
            .findings
            .first()
            .map(|f| SharedString::from(f.summary.clone()))
            .unwrap_or_else(|| {
                SharedString::from(nsh_core::t!(
                    "mail.reader.attachment_security_blocked_preview"
                ))
            });
        self.update(|state| {
            state.security = report;
            state.stage = Rc::new(PreviewStage::Blocked { reason });
        });
        Ok(None)
    }

    fn parsed(
        self,
        parsed: ParsedPreview,
        report: AttachmentSecurityReport,
        is_partial: bool,
        source: Option<AttachmentRef>,
    ) {
        self.update(|state| {
            if !matches!(parsed, ParsedPreview::Unsupported { .. }) {
                record_use(self.actions.store, source);
            }
            state.security = report;
            state.can_load_full = is_partial;
            state.stage = Rc::new(PreviewStage::Parsed(Box::new(parsed)));
        });
    }

    async fn render(
        self,
        data: AttachmentData,
        report: AttachmentSecurityReport,
        is_partial: bool,
        cache_root: Option<PathBuf>,
    ) {
        let extensions = self.actions.extensions;
        let message = self.message;
        let attachment = &data.attachment;
        let viewers = extensions.attachment_viewers();
        if !viewers.is_empty() {
            let safe_name = sanitize_filename(
                attachment.name.as_deref(),
                &nsh_core::t!("mail.reader.attachment_unnamed"),
            );
            let ctx_for_render = AttachmentViewerContext {
                message_id: message.get(),
                part: SharedString::from(attachment.part.0.clone()),
                name: SharedString::from(safe_name.name),
                mime_type: SharedString::from(attachment.mime_type.clone()),
                detected_mime: report.detected_mime.clone().map(SharedString::from),
                size: attachment.size,
                bytes: Rc::from(data.bytes.as_slice()),
            };
            if viewers.iter().any(|v| (v.matcher)(&ctx_for_render)) {
                self.update(|state| {
                    state.security = report;
                    state.can_load_full = is_partial;
                    let source = std::cell::Cell::new(data.source);
                    state.stage = Rc::new(PreviewStage::Custom(Rc::new(move || {
                        let Some(viewer) = extensions.render_attachment_viewer(&ctx_for_render)
                        else {
                            return view().into_element();
                        };
                        if self.current() {
                            record_use(self.actions.store, source.take());
                        }
                        viewer
                    })));
                });
                return;
            }
        }

        let att_for_parse = attachment.clone();
        let bytes = data.bytes;
        let parsed = blocking(move || {
            parse_attachment_preview(&att_for_parse, &bytes, is_partial, cache_root.as_deref())
        })
        .await
        .map_err(|e| e.to_string())
        .and_then(|r| r);

        if !self.current() {
            return;
        }

        match parsed {
            Ok(parsed) => self.parsed(parsed, report, is_partial, data.source),
            Err(err) => {
                log::warn!("attachment preview parse failed: {err}");
                self.update(|state| {
                    state.security = report;
                    state.can_load_full = is_partial;
                    state.stage = Rc::new(PreviewStage::Parsed(Box::new(
                        crate::attachment_preview::ParsedPreview::Unsupported {
                            mime: attachment.mime_type.clone(),
                        },
                    )));
                });
            }
        }
    }
}

async fn extract_entry(
    data: AttachmentData,
    entry_path: String,
) -> Result<AttachmentData, Message> {
    let parent = data.attachment;
    let archive_kind = match classify_format(&parent, None) {
        AttachmentFormat::Archive { kind } => kind,
        _ => ArchiveFormat::Zip,
    };
    let entry_name = entry_path
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or_default()
        .to_owned();
    let part = PartId(format!("{}!{entry_path}", parent.part.0));
    let entry_bytes =
        blocking(move || extract_archive_entry(&data.bytes, archive_kind, &entry_path))
            .await
            .map_err(|e| Message::Internal(e.to_string()))?
            .map_err(Message::Unavailable)?;
    Ok(AttachmentData {
        source: None,
        attachment: Attachment {
            part,
            name: Some(entry_name),
            mime_type: "application/octet-stream".to_owned(),
            size: u64::try_from(entry_bytes.len()).unwrap_or(u64::MAX),
            content_id: None,
            inline: false,
            location: AttachmentLocation::Cached,
        },
        bytes: Arc::new(entry_bytes),
    })
}

/// A real MIME part can be fetched on demand. An extracted entry is already
/// complete; its synthetic part id is only for viewers and inspectors.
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
    source: Option<AttachmentRef>,
    attachment: Attachment,
    bytes: Arc<Vec<u8>>,
}

impl AttachmentData {
    fn save(self, dir: &Path, name: &str) -> std::io::Result<(PathBuf, Option<AttachmentRef>)> {
        let path = write_unique(dir, name, &self.bytes)?;
        Ok((path, self.source))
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

    #[test]
    fn exporting_duplicate_names_never_replaces_an_existing_file() {
        let folder = tempfile::tempdir().unwrap();
        let dir = folder.path();
        std::fs::write(dir.join("report.csv"), b"existing").unwrap();
        let first = write_unique(dir, "report.csv", b"first").unwrap();
        let second = write_unique(dir, "report.csv", b"second").unwrap();
        assert_eq!(std::fs::read(dir.join("report.csv")).unwrap(), b"existing");
        assert_eq!(std::fs::read(first).unwrap(), b"first");
        assert_eq!(std::fs::read(second).unwrap(), b"second");
        assert!(write_unique(dir, "../report.csv", b"escape").is_err());
    }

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
    fn save_as_replaces_the_file_it_names_and_leaves_nothing_beside_it() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("report.csv");
        std::fs::write(&path, b"a much longer old report").unwrap();
        write_file(&path, b"new").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"new");
        // A folder of that name cannot be replaced by a file.
        let taken = folder.path().join("taken");
        std::fs::create_dir(&taken).unwrap();
        std::fs::write(taken.join("inside"), b"kept").unwrap();
        assert!(write_file(&taken, b"new").is_err());
        assert_eq!(std::fs::read_dir(folder.path()).unwrap().count(), 2);
    }

    #[cfg(unix)]
    #[test]
    fn save_as_keeps_the_permissions_and_links_of_the_file_it_replaces() {
        use std::{
            fs::Permissions,
            os::unix::fs::{PermissionsExt, symlink},
        };

        let folder = tempfile::tempdir().unwrap();
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        let real = folder.path().join("real.csv");
        std::fs::write(&real, b"old").unwrap();
        std::fs::set_permissions(&real, Permissions::from_mode(0o600)).unwrap();
        let link = folder.path().join("link.csv");
        symlink("real.csv", &link).unwrap();
        write_file(&link, b"new").unwrap();
        assert!(link.is_symlink());
        assert_eq!(std::fs::read(&real).unwrap(), b"new");
        assert_eq!(mode(&real), 0o600);

        // A link may name a file that is still to come.
        let ahead = folder.path().join("ahead.csv");
        symlink("later.csv", &ahead).unwrap();
        write_file(&ahead, b"first").unwrap();
        assert!(ahead.is_symlink());
        assert_eq!(
            std::fs::read(folder.path().join("later.csv")).unwrap(),
            b"first"
        );

        std::fs::set_permissions(&real, Permissions::from_mode(0o400)).unwrap();
        assert!(write_file(&real, b"newer").is_err());
        assert_eq!(std::fs::read(&real).unwrap(), b"new");
        assert_eq!(std::fs::read_dir(folder.path()).unwrap().count(), 4);
    }

    #[cfg(unix)]
    #[test]
    fn save_as_refuses_a_pipe_instead_of_waiting_for_its_reader() {
        use std::os::unix::fs::FileTypeExt;

        let folder = tempfile::tempdir().unwrap();
        let pipe = folder.path().join("pipe");
        let made = std::process::Command::new("mkfifo").arg(&pipe).status();
        assert!(made.unwrap().success());
        assert!(write_file(&pipe, b"new").is_err());
        let kind = std::fs::symlink_metadata(&pipe).unwrap().file_type();
        assert!(kind.is_fifo());
    }

    #[test]
    fn save_as_leaves_the_unfinished_file_of_another_save_alone() {
        let folder = tempfile::tempdir().unwrap();
        let left: Vec<_> = (0..64)
            .map(|n| {
                let name = format!(".fluxmail-{}-{n}.partial", std::process::id());
                folder.path().join(name)
            })
            .collect();
        for path in &left {
            std::fs::write(path, b"other").unwrap();
        }
        let path = folder.path().join("report.csv");
        write_file(&path, b"new").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"new");
        for path in &left {
            assert_eq!(std::fs::read(path).unwrap(), b"other");
        }
    }

    #[test]
    fn only_successful_exports_return_history_sources() {
        let dir = tempfile::tempdir().unwrap();
        let export = |id: &str| {
            let attachment = Attachment {
                part: PartId(id.into()),
                name: None,
                mime_type: "text/plain".into(),
                size: 1,
                content_id: None,
                inline: false,
                location: AttachmentLocation::Cached,
            };
            AttachmentData {
                source: history_source(MessageId::new(1), Some(42), &attachment),
                attachment,
                bytes: Arc::new(vec![1]),
            }
        };
        let used: Vec<_> = [("1", "a.txt"), ("2", "../b.txt"), ("secure:3", "c.txt")]
            .into_iter()
            .filter_map(|(id, name)| export(id).save(dir.path(), name).ok()?.1)
            .collect();
        assert_eq!(
            used,
            [AttachmentRef {
                message: MessageId::new(1),
                generation: 42,
                part: PartId("1".into()),
            }]
        );
        assert_eq!(std::fs::read(dir.path().join("c.txt")).unwrap(), [1]);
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

    #[test]
    fn retry_repeats_full_download_or_entry_without_exposing_the_archive() {
        let mut state = AttachmentPreviewState {
            message: MessageId::new(1),
            generation: None,
            attachments: Rc::from([Attachment {
                part: PartId("2".into()),
                name: Some("bundle.zip".into()),
                mime_type: "application/zip".into(),
                size: 2_000_000,
                content_id: None,
                inline: false,
                location: AttachmentLocation::Remote,
            }]),
            index: 0,
            request: PreviewRequest::Full,
            extracted: None,
            can_load_full: false,
            security: AttachmentSecurityReport::default(),
            stage: Rc::new(PreviewStage::Failed),
            request_seq: 1,
        };
        assert_eq!(
            state.navigate(PreviewCommand::Retry),
            Some((0, PreviewRequest::Full))
        );
        state.request = PreviewRequest::Entry("reports/march.txt".into());
        assert_eq!(
            state.navigate(PreviewCommand::Retry),
            Some((0, PreviewRequest::Entry("reports/march.txt".into())))
        );
        assert!(state.active_file().is_none());
        assert_eq!(
            state.navigate(PreviewCommand::BackToArchive),
            Some((0, PreviewRequest::Automatic))
        );
    }
}
