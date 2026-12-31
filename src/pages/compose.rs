//! Independent compose tab (desktop) and modal (compact) supporting rich text,
//! Markdown with live split preview, file attachments, full-row sender picker,
//! and recipient chips with contact suggestions and address-book selection.

mod delivery;
mod editing;
mod files;
mod key_lookup;
mod meeting;
mod merge;
mod options;
mod preflight;
mod recipients;
mod replies;
mod security;
mod sender;
mod templates;

use std::{
    cell::{Cell, RefCell},
    collections::{BTreeSet, HashMap, HashSet},
    rc::Rc,
    sync::Arc,
    time::Duration,
};

use fluxmail_proto::{
    AttachmentContent, ComposeId, Correspondent, Draft, Event, NewAttachment, NewInvitation,
    Priority, Protection, QuoteKind, QuoteLabels, QuoteRequest, QuoteStyle, QuotedBody,
    ScheduledSend,
};
use nsh_core::{element::create_root, file_dialog::FileDialog, prelude::*};

pub(crate) use self::editing::{edit_draft, edit_outgoing};
use self::{
    files::{ImportOutcome, Outgoing, apply_imports, read_import},
    merge::Merge,
    options::{DeliveryChoice, Options},
    recipients::{
        Field, RecipientLists, RecipientSession, Recipients, Row, parse_recipient_tokens,
    },
    security::{Security, Verdict},
};

use crate::{
    extensions::{ComposeContext, SlotId, SurfaceId, ensure_extensions},
    i18n::tr,
    mail_security::format_file_size,
    nav::{ComposeRequest, MailTarget, Nav, ensure_nav, new_draft},
    picked_file::PickedFile,
    recipient::recipient_address,
    store::{
        ComposeSender, Message, StagedFile, Store, Submission, next_compose_id,
        quote_offset_minutes, use_store,
    },
    ui::{
        self, BodyHeight, ButtonSize, FilterTab, Icon, ModalPlacement, RichDocSession, Variant,
        escape_plain_html, markdown_to_html_and_text,
    },
};

const MOBILE_DIALOG_WIDTH: Points = px(560.0);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum EditorMode {
    #[default]
    RichText,
    Markdown,
}

/// Only added files belong to the editable template, even when the user can
/// individually remove a file carried by a forward.
#[derive(Clone, Copy, PartialEq, Eq)]
enum AttachmentOrigin {
    Added,
    Reply,
    Forward,
}

#[derive(Clone, PartialEq)]
struct AttachedFile {
    id: u64,
    origin: AttachmentOrigin,
    attachment: NewAttachment,
    lease: Option<StagedFile>,
    source_address: Option<SharedString>,
}

impl AttachedFile {
    fn removable(&self) -> bool {
        match self.origin {
            AttachmentOrigin::Added => true,
            AttachmentOrigin::Reply => false,
            AttachmentOrigin::Forward => self.attachment.content_id.is_none(),
        }
    }
}

fn attachment_size(attachment: &NewAttachment) -> Option<u64> {
    match &attachment.content {
        AttachmentContent::Bytes(bytes) => u64::try_from(bytes.0.len()).ok(),
        AttachmentContent::Staged { size, .. } => Some(*size),
        AttachmentContent::Part { .. } | AttachmentContent::Message(_) => None,
    }
}

#[derive(Clone, PartialEq)]
struct Prepared {
    senders: Vec<ComposeSender>,
    quote: Option<Rc<Draft>>,
    /// `quote` without the signature it was made with, when it holds one.
    unsigned: Option<Rc<QuotedBody>>,
    initial_body: Option<SharedString>,
    initial_to: Vec<Correspondent>,
}

/// Pure-data snapshot persisted across tab switches so no NSH signals ever
/// outlive their reactive owner.
#[derive(Clone)]
struct ComposeSnapshot {
    prepared: Prepared,
    sender: ComposeSender,
    to_chips: Vec<Correspondent>,
    to_input: String,
    cc_chips: Vec<Correspondent>,
    cc_input: String,
    bcc_chips: Vec<Correspondent>,
    bcc_input: String,
    show_cc: bool,
    show_bcc: bool,
    subject: String,
    meeting: Option<NewInvitation>,
    meeting_source: Option<meeting::Source>,
    editor_mode: EditorMode,
    md_preview: bool,
    markdown: String,
    rich_doc: RichDocSession,
    attachments: Vec<AttachedFile>,
    next_attachment_id: u64,
    priority: Option<Priority>,
    request_receipt: bool,
    protection: Option<Protection>,
    protection_chosen: bool,
    delivery: DeliveryChoice,
    schedule: Option<ScheduledSend>,
    sealed: bool,
    dirty: Cell<bool>,
}

/// Where the keyboard goes once that part of the composer appears.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Landing {
    Recipients(Field),
    Body,
}

impl Landing {
    /// Where writing starts in a message just opened.
    fn first(request: &ComposeRequest) -> Self {
        match request {
            ComposeRequest::New
            | ComposeRequest::NewTo(_)
            | ComposeRequest::NewToMany(_)
            | ComposeRequest::Forward(_) => Self::Recipients(Field::To),
            _ => Self::Body,
        }
    }

    /// Whether the part appearing now is the one to land on, which happens
    /// once: a part made again later leaves the keyboard where it is.
    fn take(self, landing: Stored<Option<Self>>) -> bool {
        landing.with(|at| {
            let here = *at == Some(self);
            if here {
                *at = None;
            }
            here
        })
    }
}
/// Reactive state of one compose session, owned by the cache's creator so a
/// remounted editor follows a submission or import that finished while it was
/// away.
#[derive(Clone, Copy)]
struct ComposeState {
    busy: Signal<bool>,
    pending: Signal<Option<Action>>,
    issue: Signal<Option<Issue>>,
    dirty: Signal<bool>,
    importing: Signal<bool>,
    saved_notice: Signal<bool>,
    waiting: Signal<Option<Waiting>>,
    reply_history: Stored<replies::History>,
    merge: Stored<Option<Merge>>,
}

/// Persistent cache for open compose sessions: snapshots of their work,
/// reactive per-session state and attachment imports still arriving. It
/// outlives the replaceable editors and surfaces so switching tabs or
/// composers never loses work, lets a running submission be started again,
/// or leaves completion writing a disposed editor's signals.
#[derive(Clone, Copy)]
pub(crate) struct ComposeTabCache {
    snapshots: Stored<HashMap<u64, Rc<ComposeSnapshot>>>,
    states: Stored<HashMap<u64, ComposeState>>,
    owners: Stored<HashMap<u64, Owner>>,
    pending_imports: Stored<HashMap<u64, Vec<ImportOutcome>>>,
    active_imports: Stored<HashMap<u64, usize>>,
    import_tasks: Stored<HashMap<u64, Vec<Spawned<()>>>>,
    active: Stored<HashSet<u64>>,
    imports_changed: Signal<u64>,
    nav: Option<Nav>,
    mobile: bool,
}

/// Returns the app's compose cache, creating it at this owner when none was
/// provided at the root (a custom shell's root provider does the same). The
/// desktop workbench and mobile composer both read this cache, so replacing
/// either surface never disposes state a submission still owns.
pub(crate) fn ensure_compose_cache(nav: Nav) -> ComposeTabCache {
    if let Some(existing) = use_context::<ComposeTabCache>() {
        return existing;
    }
    let cache = ComposeTabCache::new(Some(nav), !is_desktop());
    provide_context(cache);
    cache
}

impl ComposeTabCache {
    fn new(nav: Option<Nav>, mobile: bool) -> Self {
        Self {
            snapshots: stored(HashMap::new()),
            states: stored(HashMap::new()),
            owners: stored(HashMap::new()),
            pending_imports: stored(HashMap::new()),
            active_imports: stored(HashMap::new()),
            import_tasks: stored(HashMap::new()),
            active: stored(HashSet::new()),
            imports_changed: signal(0),
            nav,
            mobile,
        }
    }

    /// Notes that compose session `id` is open (and so may keep cached work).
    fn open(&self, id: u64) {
        self.active.with(|ids| {
            ids.insert(id);
        });
    }

    /// Whether compose session `id` is still open.
    fn is_active(&self, id: u64) -> bool {
        self.active.with(|ids| ids.contains(&id))
    }

    /// Whether session `id` is still open in the navigation, so a teardown
    /// that came from closing it may skip capturing work nobody will restore.
    fn is_open(&self, id: u64) -> bool {
        match self.nav {
            Some(nav) if self.mobile => nav.mobile_composer_open(id),
            Some(nav) => untracked(|| nav.compose_meta(id)).is_some(),
            None => self.is_active(id),
        }
    }

    /// The disposable owner of compose session `id`: its reactive state and
    /// import tasks live under it, so evicting the session frees them all.
    /// Independent of the cache's creator so it lives until explicitly
    /// disposed (or the process ends).
    fn owner_of(&self, id: u64) -> Owner {
        if let Some(owner) = self.owners.with(|map| map.get(&id).copied()) {
            return owner;
        }
        let (owner, ()) = create_root(|| ());
        self.owners.with(|map| *map.entry(id).or_insert(owner))
    }

    /// The per-session reactive state, created under the session's own owner
    /// so it survives every editor and surface under the cache until evicted.
    fn state(&self, id: u64, initial_dirty: bool) -> ComposeState {
        if let Some(existing) = self.state_of(id) {
            return existing;
        }
        let owner = self.owner_of(id);
        let state = owner.run(|| ComposeState {
            busy: signal(false),
            pending: signal(None),
            issue: signal(None),
            dirty: signal(initial_dirty),
            importing: signal(false),
            saved_notice: signal(false),
            waiting: signal(None),
            reply_history: stored(Default::default()),
            merge: stored(None),
        });
        self.states.with(|map| *map.entry(id).or_insert(state))
    }

    /// The mail merge of compose session `id`, made once under the session's
    /// own owner: its table and results stay while the editor is away.
    fn merge(&self, id: u64, create: impl FnOnce() -> Merge) -> Merge {
        let slot = self.state(id, false).merge;
        if let Some(merge) = slot.with(|slot| *slot) {
            return merge;
        }
        let merge = self.owner_of(id).run(create);
        slot.with(|slot| *slot = Some(merge));
        merge
    }

    fn state_of(&self, id: u64) -> Option<ComposeState> {
        self.states.with(|map| map.get(&id).copied())
    }

    fn get(&self, id: u64) -> Option<Rc<ComposeSnapshot>> {
        self.snapshots.with(|map| map.get(&id).cloned())
    }

    fn save(&self, id: u64, snapshot: Rc<ComposeSnapshot>) {
        if !self.is_active(id) {
            return;
        }
        self.snapshots.with(|map| {
            map.insert(id, snapshot);
        });
    }

    /// Evicts everything cached for a closed compose session and stops any
    /// attachment reads still running for it.
    fn remove(&self, id: u64) {
        self.active.with(|ids| {
            ids.remove(&id);
        });
        self.snapshots.with(|map| {
            map.remove(&id);
        });
        self.states.with(|map| {
            map.remove(&id);
        });
        let owner = self.owners.with(|map| map.remove(&id));
        self.pending_imports.with(|map| {
            map.remove(&id);
        });
        self.active_imports.with(|map| {
            map.remove(&id);
        });
        self.import_tasks.with(|map| {
            map.remove(&id);
        });
        if let Some(owner) = owner {
            owner.dispose();
        }
    }

    /// Drops every cached thing that belongs to a compose session that is no
    /// longer open. Runs from the cache creator's owner, so it also evicts a
    /// tab that was closed without ever mounting its editor again.
    pub(crate) fn retain(&self, open: impl Fn(u64) -> bool) {
        self.active.with(|ids| ids.retain(|id| open(*id)));
        self.snapshots.with(|map| map.retain(|id, _| open(*id)));
        self.states.with(|map| map.retain(|id, _| open(*id)));
        let mut evicted = Vec::new();
        self.owners.with(|map| {
            map.retain(|id, owner| {
                if open(*id) {
                    return true;
                }
                evicted.push(*owner);
                false
            });
        });
        self.pending_imports
            .with(|map| map.retain(|id, _| open(*id)));
        self.active_imports
            .with(|map| map.retain(|id, _| open(*id)));
        self.import_tasks.with(|map| map.retain(|id, _| open(*id)));
        for owner in evicted {
            owner.dispose();
        }
    }

    /// Starts a submission for `id`; fails when one is already running, so a
    /// remounted editor cannot send the same draft twice.
    fn begin(&self, id: u64, action: Action) -> bool {
        if !self.is_active(id) {
            return false;
        }
        let state = self.state(id, false);
        if state.pending.get_untracked().is_some() {
            return false;
        }
        state.pending.set(Some(action));
        state.busy.set(true);
        self.sync_nav_state(id);
        true
    }

    /// Notes that the submission for `id` ended, whether or not its editor is
    /// still mounted.
    fn finish(&self, id: u64) {
        if let Some(state) = self.state_of(id) {
            state.pending.set(None);
            state.busy.set(false);
            state.waiting.set(None);
        }
        self.sync_nav_state(id);
    }

    fn store_issue(&self, id: u64, issue: Issue) {
        if let Some(state) = self.state_of(id) {
            state.issue.set(Some(issue));
        }
    }

    fn mark_dirty(&self, id: u64) {
        if !self.is_active(id) {
            return;
        }
        if let Some(state) = self.state_of(id) {
            state.dirty.set(true);
            state.saved_notice.set(false);
        }
        self.snapshots.with(|map| {
            if let Some(snapshot) = map.get(&id) {
                snapshot.dirty.set(true);
            }
        });
        self.sync_nav_state(id);
    }

    fn mark_clean(&self, id: u64) {
        if let Some(state) = self.state_of(id) {
            state.dirty.set(false);
        }
        self.snapshots.with(|map| {
            if let Some(snapshot) = map.get(&id) {
                snapshot.dirty.set(false);
            }
        });
        self.sync_nav_state(id);
    }

    /// Writes the session's dirty, busy and importing flags to the navigation
    /// so a close, switch or replacement decision sees completion that
    /// happened while the editor was disposed.
    fn sync_nav_state(&self, id: u64) {
        let Some(nav) = self.nav else {
            return;
        };
        let Some(state) = self.state_of(id) else {
            return;
        };
        let dirty = state.dirty.get_untracked();
        let busy = state.busy.get_untracked();
        let importing = state.importing.get_untracked();
        if self.mobile {
            nav.set_mobile_composer_state(id, dirty, busy, importing);
        } else {
            nav.set_compose_dirty(id, dirty);
            nav.set_compose_busy(id, busy);
        }
    }

    fn refresh_importing(&self, id: u64) {
        let active = self
            .active_imports
            .with(|map| map.get(&id).copied().unwrap_or(0));
        let queued = self
            .pending_imports
            .with(|map| map.get(&id).is_some_and(|outcomes| !outcomes.is_empty()));
        let importing = active > 0 || queued;
        let Some(state) = self.state_of(id) else {
            return;
        };
        if state.importing.get_untracked() != importing {
            state.importing.set(importing);
            self.sync_nav_state(id);
        }
    }

    fn finish_import_task(&self, id: u64) {
        if !self.is_active(id) {
            return;
        }
        self.active_imports.with(|map| match map.get(&id).copied() {
            Some(1) => {
                map.remove(&id);
            }
            Some(count) => {
                map.insert(id, count.saturating_sub(1));
            }
            None => {}
        });
        self.refresh_importing(id);
    }

    /// Picks files under the session's owner, so switching away from the
    /// editor does not cancel the picker or the reads; evicting the session
    /// disposes that owner and cancels them.
    fn pick_imports(&self, id: u64, dialog: FileDialog, store: Store) {
        if !self.is_active(id) {
            return;
        }
        self.active_imports
            .with(|map| *map.entry(id).or_default() += 1);
        self.refresh_importing(id);
        let cache = *self;
        let owner = self.owner_of(id);
        let task = owner.run(|| {
            spawn(async move {
                let Ok(paths) = dialog.open_files().await else {
                    cache.finish_import_task(id);
                    return;
                };
                // Those left when the editor closes go as the loop ends.
                let files = PickedFile::all(paths);
                if !files.is_empty() {
                    cache.mark_dirty(id);
                    if let Some(state) = cache.state_of(id) {
                        forget_file_problems(state.issue);
                    }
                }
                for file in files {
                    if !cache.is_active(id) {
                        break;
                    }
                    let outcome = read_import(file, store).await;
                    if !cache.is_active(id) {
                        break;
                    }
                    cache.push_import(id, outcome);
                }
                cache.finish_import_task(id);
            })
        });
        self.import_tasks.with(|map| {
            map.entry(id).or_default().push(task);
        });
    }

    fn push_import(&self, id: u64, outcome: ImportOutcome) {
        if !self.is_active(id) {
            return;
        }
        let accepted = outcome.is_ok();
        self.pending_imports.with(|map| {
            map.entry(id).or_default().push(outcome);
        });
        if accepted {
            self.mark_dirty(id);
        }
        self.refresh_importing(id);
        self.imports_changed
            .update(|revision| *revision = revision.wrapping_add(1));
    }

    fn take_imports(&self, id: u64) -> Vec<ImportOutcome> {
        let outcomes = self
            .pending_imports
            .with(|map| map.remove(&id))
            .unwrap_or_default();
        if !outcomes.is_empty() {
            self.refresh_importing(id);
        }
        outcomes
    }
}

#[derive(Clone)]
struct ComposeSession {
    compose: ComposeId,
    prepared: Signal<Option<Result<Prepared, PrepareError>>>,
    restored: Stored<Option<Rc<ComposeSnapshot>>>,
    active_fields: Stored<Option<ComposeFields>>,
    revision: Signal<u32>,
    busy: Signal<bool>,
    dirty: Signal<bool>,
    title: Signal<Option<SharedString>>,
    pending: Signal<Option<Action>>,
    issue: Signal<Option<Issue>>,
    importing: Signal<bool>,
    saved_notice: Signal<bool>,
    waiting: Signal<Option<Waiting>>,
    reply_history: Stored<replies::History>,
    editor_mode: Signal<EditorMode>,
    md_preview: Signal<bool>,
    selection_rev: Signal<u64>,
    /// Not a signal: a submission still reads it once the editor is gone.
    request: Rc<RefCell<ComposeRequest>>,
    /// The place selected as it opened: a new message is from its account.
    place: Option<MailTarget>,
    landing: Stored<Option<Landing>>,
    /// Where the work goes when the editor is taken down (a desktop tab
    /// switched away, a phone's message put to wait), if anywhere.
    cache: Option<ComposeTabCache>,
}

impl ComposeSession {
    fn start(
        store: Store,
        compose: ComposeId,
        request: ComposeRequest,
        place: Option<MailTarget>,
        cache: Option<ComposeTabCache>,
    ) -> Self {
        let snapshot = match cache {
            Some(cache) => {
                cache.open(compose.0);
                cache.get(compose.0)
            }
            None => None,
        };
        let (prepared_init, editor_mode_init, md_preview_init, dirty_init, title_init) =
            match &snapshot {
                Some(snap) => {
                    let trimmed = snap.subject.trim();
                    let title =
                        (!trimmed.is_empty()).then(|| SharedString::from(trimmed.to_owned()));
                    (
                        Some(Ok(snap.prepared.clone())),
                        snap.editor_mode,
                        snap.md_preview,
                        snap.dirty.get(),
                        title,
                    )
                }
                None => {
                    // A reply handed off by the reader already contains the
                    // user's work, even before the editor receives a key.
                    let dirty = match &request {
                        ComposeRequest::Reply(_, Some(text))
                        | ComposeRequest::ReplyAll(_, Some(text)) => !text.trim().is_empty(),
                        ComposeRequest::Edit(edited) => edited.unsaved,
                        ComposeRequest::WithAttachments { .. } => true,
                        _ => false,
                    };
                    (None, EditorMode::RichText, true, dirty, None)
                }
            };
        let needs_load = snapshot.is_none();
        // A phone's keyboard would cover the message before it is seen.
        let landing = (needs_load && is_desktop()).then(|| Landing::first(&request));
        let state = cache.map(|cache| cache.state(compose.0, dirty_init));
        let session = Self {
            compose,
            prepared: signal(prepared_init),
            restored: stored(snapshot),
            active_fields: stored(None),
            revision: signal(0),
            busy: state.map_or_else(|| signal(false), |state| state.busy),
            dirty: state.map_or_else(|| signal(dirty_init), |state| state.dirty),
            title: signal(title_init),
            pending: state.map_or_else(|| signal(None), |state| state.pending),
            issue: state.map_or_else(|| signal(None), |state| state.issue),
            importing: state.map_or_else(|| signal(false), |state| state.importing),
            saved_notice: state.map_or_else(|| signal(false), |state| state.saved_notice),
            waiting: state.map_or_else(|| signal(None), |state| state.waiting),
            reply_history: state
                .map_or_else(|| stored(Default::default()), |state| state.reply_history),
            editor_mode: signal(editor_mode_init),
            md_preview: signal(md_preview_init),
            selection_rev: signal(0),
            request: Rc::new(RefCell::new(request)),
            place,
            landing: stored(landing),
            cache,
        };
        if needs_load {
            session.load(store);
        }
        session
    }

    fn load(&self, store: Store) {
        let req = self.request.borrow().clone();
        let place = self.place;
        let compose = self.compose;
        let prepared = self.prepared;
        let title = self.title;
        prepared.set(None);
        store.run_operation(async move {
            let result = prepare_request(req, place, store, compose).await;
            match &result {
                Ok(data) => {
                    if let Some(subject) = data
                        .quote
                        .as_deref()
                        .map(|draft| draft.subject.trim())
                        .filter(|subject| !subject.is_empty())
                    {
                        title.try_set(Some(SharedString::from(subject.to_owned())));
                    }
                }
                Err(PrepareError::Load(error)) => {
                    store.report("compose.load_failed", error.clone());
                }
                Err(PrepareError::Recipients(_)) => {}
            }
            prepared.try_set(Some(result));
        });
    }

    fn capture_snapshot(&self) -> Option<ComposeSnapshot> {
        untracked(|| {
            let mut prepared = match self.prepared.try_get().flatten() {
                Some(Ok(data)) => data,
                _ => return None,
            };
            let fields = self.active_fields.try_with(|slot| slot.clone()).flatten()?;
            prepared.quote = fields.quote.try_get()?;
            prepared.unsigned = fields.unsigned.try_get()?;
            Some(ComposeSnapshot {
                prepared,
                sender: fields.sender.try_get()?,
                to_chips: fields.to_chips.try_get()?,
                to_input: fields.to_input.try_get()?,
                cc_chips: fields.cc_chips.try_get()?,
                cc_input: fields.cc_input.try_get()?,
                bcc_chips: fields.bcc_chips.try_get()?,
                bcc_input: fields.bcc_input.try_get()?,
                show_cc: fields.show_cc.try_get()?,
                show_bcc: fields.show_bcc.try_get()?,
                subject: fields.subject.try_get()?,
                meeting: fields.meeting.try_get()?,
                meeting_source: fields.meeting_source.try_get()?,
                editor_mode: self.editor_mode.try_get()?,
                md_preview: self.md_preview.try_get()?,
                markdown: fields.markdown.try_get()?,
                rich_doc: fields.rich_doc.clone(),
                attachments: fields.attachments.try_get()?,
                next_attachment_id: fields.next_attachment_id.try_with(|n| *n).unwrap_or(1),
                priority: fields.priority.try_get()?,
                request_receipt: fields.request_receipt.try_get()?,
                protection: fields.protection.try_get()?,
                protection_chosen: fields.protection_chosen.try_get()?,
                delivery: fields.delivery.try_get()?,
                schedule: fields.schedule.try_get()?,
                sealed: fields.sealed.try_get()?,
                dirty: Cell::new(self.dirty.try_get().unwrap_or(false)),
            })
        })
    }
}

/// Renders an open desktop compose tab inside the workbench body.
pub(crate) fn compose_tab(id: u64, cache: ComposeTabCache) -> impl IntoElement {
    let store = use_store();
    let nav = ensure_nav();
    // A tab on its way out has no meta left, and nothing to show.
    let Some(meta) = nav.compose_meta(id) else {
        return view().into_element();
    };
    let session = ComposeSession::start(
        store,
        ComposeId(id),
        meta.request,
        Some(meta.place),
        Some(cache),
    );
    let title_sig = session.title;
    let dirty_sig = session.dirty;
    let busy_sig = session.busy;
    effect(move || {
        nav.set_compose_title(id, title_sig.get());
    });
    effect(move || {
        nav.set_compose_dirty(id, dirty_sig.get());
    });
    effect(move || {
        nav.set_compose_busy(id, busy_sig.get());
    });
    // The editor has kept its work in the cache by now; a closed tab's
    // work goes with it.
    cleanup(move || {
        if untracked(|| nav.compose_meta(id)).is_none() {
            cache.remove(id);
        }
    });
    let on_sent = move || nav.force_close_compose(id);
    compose_surface(store, session, on_sent).into_element()
}

/// Standalone composer surface (for custom layouts or isolated previews).
pub(crate) fn compose_standalone(
    request: ComposeRequest,
    on_sent: impl Fn() + Copy + 'static,
) -> impl IntoElement {
    let store = use_store();
    let id = next_compose_id();
    let session = ComposeSession::start(store, id, request, None, None);
    compose_surface(store, session, on_sent)
}

/// The composer off the desktops, which closes itself once the message is
/// sent: a phone gives it the whole screen, a wider window a dialog. A
/// message started while another is being written shows over it; the other
/// waits, its work kept, and comes back once the new one is sent or closed.
pub(crate) fn mobile_compose_dialog() -> impl IntoElement {
    let store = use_store();
    let nav = ensure_nav();
    let cache = ensure_compose_cache(nav);
    effect(move || {
        // Tracks every change to the mobile stack, including a waiting message
        // closed without ever being shown again.
        let _ = nav.mobile_composer();
        cache.retain(|id| untracked(|| nav.mobile_composer_open(id)));
    });
    let shown = computed(move || nav.mobile_composer_id());
    dynamic(move || {
        shown
            .get()
            .map(|id| untracked(|| mobile_composer(store, nav, cache, id)))
    })
}

fn mobile_composer(store: Store, nav: Nav, cache: ComposeTabCache, id: u64) -> AnyElement {
    let Some(entry) = nav.mobile_composer().filter(|compose| compose.id == id) else {
        return view().into_element();
    };
    let session = ComposeSession::start(
        store,
        ComposeId(id),
        entry.request.clone(),
        Some(entry.place),
        Some(cache),
    );
    let dirty = session.dirty;
    let busy = session.busy;
    let importing = session.importing;
    effect(move || nav.set_mobile_composer_state(id, dirty.get(), busy.get(), importing.get()));
    // The editor has kept its work in the cache by now; only a message
    // still waiting needs it.
    cleanup(move || {
        if !nav.mobile_composer_open(id) {
            cache.remove(id);
        }
    });
    let dismiss = move || nav.close_mobile_composer(id);
    let close = move || {
        if busy.get_untracked() {
            return;
        }
        if !dirty.get_untracked() {
            dismiss();
            return;
        }
        spawn(async move {
            match ui::confirm_destructive(
                nsh_core::t!("compose.discard_title"),
                "compose.discard_hint",
                "compose.discard",
            )
            .await
            {
                Ok(true) => dismiss(),
                Ok(false) => {}
                Err(error) => store.report("notifications.discard_confirmation", error),
            }
        });
    };
    let waiting = move || match nav.waiting_composers() {
        0 => String::new(),
        1 => nsh_core::t!("compose.waiting_one"),
        count => nsh_core::t!("compose.waiting_many", count = count),
    };
    // The recipient card can navigate to mail. Suspend the native
    // dialog, not the compose session that owns the draft.
    let title = tr(entry.request.fallback_title_key());
    when(
        move || !nav.composer_suspended(),
        move || {
            let body = view()
                .child(ui::dialog_header_with_disabled_close(
                    title,
                    move || busy.get(),
                    close,
                ))
                .child(when(
                    move || nav.waiting_composers() > 0,
                    move || {
                        ui::dialog_notice(
                            waiting,
                            tr("compose.switch"),
                            move || busy.get() || importing.get(),
                            move || nav.cycle_mobile_composers(),
                        )
                    },
                ))
                .child(compose_surface(store, session.clone(), dismiss))
                .style_when(ui::is_compact, |s| s.flex_1().min_h(px(0.0)))
                .style_when(
                    || !ui::is_compact(),
                    |s| s.max_h(move || px((window().height.0 - 80.0).max(320.0))),
                );
            ui::modal(
                title,
                MOBILE_DIALOG_WIDTH,
                ModalPlacement::Adaptive,
                close,
                body,
            )
        },
    )
    .into_element()
}

#[derive(Clone, PartialEq)]
enum PrepareError {
    Load(Message),
    Recipients(Issue),
}

impl From<Message> for PrepareError {
    fn from(error: Message) -> Self {
        Self::Load(error)
    }
}

impl From<Issue> for PrepareError {
    fn from(issue: Issue) -> Self {
        Self::Recipients(issue)
    }
}

fn validate_initial_to(mut people: Vec<Correspondent>) -> Result<Vec<Correspondent>, Issue> {
    for person in &mut people {
        person.address = recipient_address(&person.address)
            .ok_or(Issue::InvalidAddress(Field::To.label()))?
            .into();
    }
    Ok(people)
}

/// The senders a new message can be from, the default of the account
/// `place` belongs to first.
async fn new_senders(
    store: Store,
    place: Option<MailTarget>,
) -> Result<Vec<ComposeSender>, Message> {
    let mut senders = store.compose_senders().await?;
    if let Some(account) = place.and_then(|place| place.account(store)) {
        // Stable, so each account's default stays ahead of its aliases.
        senders.sort_by_key(|sender| sender.account != account);
    }
    Ok(senders)
}

async fn prepare_request(
    request: ComposeRequest,
    place: Option<MailTarget>,
    store: Store,
    compose: ComposeId,
) -> Result<Prepared, PrepareError> {
    let (message, kind, initial_body) = match request {
        ComposeRequest::New => {
            return Ok(Prepared {
                senders: new_senders(store, place).await?,
                quote: None,
                unsigned: None,
                initial_body: None,
                initial_to: Vec::new(),
            });
        }
        ComposeRequest::WithAttachments { sender, .. } => {
            let mut senders = store.compose_senders().await?;
            let index = senders
                .iter()
                .position(|current| *current == sender)
                .ok_or(Message::Label("compose.files.sender_missing"))?;
            senders.swap(0, index);
            return Ok(Prepared {
                senders,
                quote: None,
                unsigned: None,
                initial_body: None,
                initial_to: Vec::new(),
            });
        }
        ComposeRequest::NewTo(address) => {
            let initial_to = parse_recipient_tokens(&address, &[], Field::To.label())?;
            return Ok(Prepared {
                senders: new_senders(store, place).await?,
                quote: None,
                unsigned: None,
                initial_body: None,
                initial_to,
            });
        }
        ComposeRequest::NewToMany(initial_to) => {
            let initial_to = validate_initial_to(initial_to)?;
            return Ok(Prepared {
                senders: new_senders(store, place).await?,
                quote: None,
                unsigned: None,
                initial_body: None,
                initial_to,
            });
        }
        ComposeRequest::Edit(edited) => {
            let mut senders = store.compose_senders().await?;
            // Opening an outbox entry may take long enough for its sender
            // to change. Keep the original choice until the writer changes it.
            if let (Some(identity), Some(address)) =
                (edited.draft.identity, &edited.draft.expected_sender)
            {
                put_sender_first(
                    &mut senders,
                    ComposeSender {
                        account: edited.draft.account,
                        mailbox: edited.mailbox,
                        identity,
                        address: address.clone().into(),
                    },
                );
            } else {
                senders.sort_by_key(|sender| Some(sender.identity) != edited.draft.identity);
            }
            return Ok(Prepared {
                senders,
                quote: Some(Rc::clone(&edited.draft)),
                unsigned: None,
                initial_body: None,
                initial_to: Vec::new(),
            });
        }
        ComposeRequest::Reply(message, body) => (message, QuoteKind::Reply, body),
        ComposeRequest::ReplyAll(message, body) => (message, QuoteKind::ReplyAll, body),
        ComposeRequest::Forward(message) => (message, QuoteKind::ForwardInline, None),
    };
    let current = store.draft_read();
    let request = quote_request(store, message, kind, compose).await?;
    let (quote, unsigned) = store.quoted_draft(request).await?;
    current(&quote)?;
    let (quote, senders) = if Store::quote_needs_sender(&quote) {
        // Keep the original account first in the menu, without picking it.
        let mut senders = store.compose_senders().await?;
        senders.sort_by_key(|sender| sender.account != quote.account);
        (quote, senders)
    } else {
        let (quote, sender) = store.resolve_quote(quote).await?;
        let mut senders = store.compose_senders().await.unwrap_or_default();
        put_sender_first(&mut senders, sender);
        (quote, senders)
    };
    current(&quote)?;
    Ok(Prepared {
        senders,
        quote: Some(Rc::new(quote)),
        unsigned: unsigned.map(Rc::new),
        initial_body,
        initial_to: Vec::new(),
    })
}

fn put_sender_first(senders: &mut Vec<ComposeSender>, chosen: ComposeSender) {
    senders.retain(|sender| sender.identity != chosen.identity);
    senders.insert(0, chosen);
}

async fn quote_request(
    store: Store,
    message: fluxmail_proto::MessageId,
    kind: QuoteKind,
    compose: ComposeId,
) -> Result<QuoteRequest, Message> {
    let date = store.message_summary(message).await?.date;
    Ok(QuoteRequest {
        message,
        kind,
        compose,
        identity: None,
        signature_identity: None,
        style: QuoteStyle {
            attribution: nsh_core::t!("compose.quote.attribution"),
            forward_banner: nsh_core::t!("compose.quote.banner"),
            labels: QuoteLabels {
                from: nsh_core::t!("compose.from"),
                date: nsh_core::t!("compose.quote.date"),
                subject: nsh_core::t!("compose.subject"),
                to: nsh_core::t!("compose.to"),
                cc: nsh_core::t!("compose.cc"),
            },
            utc_offset_minutes: quote_offset_minutes(date),
        },
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Action {
    Save,
    Send,
    Schedule {
        at: i64,
        /// The server may hold it even if it cannot give it back.
        server_hold: bool,
    },
}

impl Action {
    fn sends(self) -> bool {
        self != Self::Save
    }

    fn submission(self) -> Submission {
        match self {
            Self::Save => Submission::SaveDraft,
            Self::Send => Submission::Send,
            Self::Schedule { at, server_hold } => Submission::Later { at, server_hold },
        }
    }
}

/// Why a submission is not queued yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Wait {
    /// The attachments are being checked by the inspectors of extensions.
    Files,
    /// The keys of the recipients are being looked at.
    Keys,
    /// Compare the replies on this device with the opening snapshot.
    Replies,
    /// The draft saved before is on its way to the server.
    Draft,
}

/// A submission that can still be called off.
#[derive(Clone, PartialEq)]
struct Waiting {
    wait: Wait,
    /// Read by the submission each time it goes on.
    called_off: Rc<Cell<bool>>,
}

/// How long a submission waits before the composer says what for.
const PATIENCE: Duration = Duration::from_millis(300);

/// Why a picked file is not attached, by the file's name.
#[derive(Debug, Clone, PartialEq, Eq)]
enum FileProblem {
    /// The checks refuse it, or the writer did once they warned.
    Refused(SharedString),
    ReadFailed(SharedString),
    /// No temporary copy of it could be kept.
    StageFailed(SharedString),
}

impl FileProblem {
    fn text(&self) -> String {
        match self {
            Self::Refused(name) => nsh_core::t!("compose.files.blocked", name = name),
            Self::ReadFailed(name) => nsh_core::t!("compose.attachment_read_failed", name = name),
            Self::StageFailed(name) => nsh_core::t!("compose.files.stage_failed", name = name),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Issue {
    NoRecipient,
    Meeting(&'static str),
    InvalidAddress(&'static str),
    /// Named in a visible field, but gets a blind copy already.
    AlreadyBlind(SharedString),
    /// The account or selected address changed while the editor was open.
    SenderMissing,
    MailboxChanged,
    ReplyReview(&'static str),
    ChooseQuoteSender,
    /// Every file of the last pick that could not be attached, or the one
    /// that could not be sent.
    Files(Vec<FileProblem>),
    AttachmentBlocked,
    /// The named attachments could not be checked: `action` waits for the
    /// writer to decide.
    Uninspected {
        action: Action,
        names: SharedString,
    },
    SchedulePast,
    Protection(SharedString),
    /// It was made from an encrypted message and would leave unencrypted:
    /// `action` waits for the writer to decide.
    Unchecked {
        action: Action,
        /// Why its keys could not be checked, when that is the reason.
        detail: Option<SharedString>,
    },
}

impl Issue {
    fn text(&self) -> SharedString {
        match self {
            Self::NoRecipient => nsh_core::t!("compose.recipient_required"),
            Self::Meeting(key) => nsh_core::t!(*key),
            Self::InvalidAddress(field) => {
                nsh_core::t!("compose.recipient_invalid", field = nsh_core::t!(*field))
            }
            Self::AlreadyBlind(address) => {
                nsh_core::t!("compose.recipient_blind", address = address)
            }
            Self::SenderMissing => nsh_core::t!("compose.files.sender_missing"),
            Self::MailboxChanged => nsh_core::t!("compose.mailbox.changed"),
            Self::ReplyReview(key) => nsh_core::t!(*key),
            Self::ChooseQuoteSender => nsh_core::t!("compose.quote.choose_sender"),
            Self::Files(problems) => problems
                .iter()
                .map(FileProblem::text)
                .collect::<Vec<_>>()
                .join("\n"),
            Self::AttachmentBlocked => nsh_core::t!("compose.attachment_send_blocked"),
            Self::Uninspected { names, .. } => {
                nsh_core::t!("compose.attachment_uninspected", names = names)
            }
            Self::SchedulePast => nsh_core::t!("compose.schedule.future"),
            Self::Protection(detail) => nsh_core::t!("compose.protection.failed", detail = detail),
            Self::Unchecked {
                action: Action::Save,
                ..
            } => nsh_core::t!("compose.security.exposes_save"),
            Self::Unchecked { detail: None, .. } => nsh_core::t!("compose.security.exposes"),
            Self::Unchecked {
                detail: Some(detail),
                ..
            } => nsh_core::t!("compose.security.unchecked", detail = detail),
        }
        .into()
    }

    /// Whether it is about who the message goes to (and so shows under the
    /// recipient rows) rather than about what is attached.
    fn about_recipients(&self) -> bool {
        matches!(
            self,
            Self::NoRecipient
                | Self::MailboxChanged
                | Self::ReplyReview(_)
                | Self::InvalidAddress(_)
                | Self::AlreadyBlind(_)
                | Self::Meeting(meeting::BLIND | meeting::SELF | meeting::DUPLICATE)
        )
    }
}

#[derive(Clone)]
struct ComposeFields {
    sender: Signal<ComposeSender>,
    quote: Signal<Option<Rc<Draft>>>,
    /// [`Prepared::unsigned`] of the latest quote.
    unsigned: Signal<Option<Rc<QuotedBody>>>,
    /// The quote may hold what was encrypted, and no message says so any more.
    sealed: Signal<bool>,
    to_chips: Signal<Vec<Correspondent>>,
    to_input: Signal<String>,
    cc_chips: Signal<Vec<Correspondent>>,
    cc_input: Signal<String>,
    bcc_chips: Signal<Vec<Correspondent>>,
    bcc_input: Signal<String>,
    show_cc: Signal<bool>,
    show_bcc: Signal<bool>,
    subject: Signal<String>,
    meeting: Signal<Option<NewInvitation>>,
    // Only the original calendar handoff owns this exclusion. An editor
    // restored after a tab switch or Undo keeps its current association.
    meeting_source: Signal<Option<meeting::Source>>,
    rich_doc: RichDocSession,
    markdown: Signal<String>,
    attachments: Signal<Vec<AttachedFile>>,
    next_attachment_id: Stored<u64>,
    priority: Signal<Option<Priority>>,
    request_receipt: Signal<bool>,
    protection: Signal<Option<Protection>>,
    /// The writer chose the protection, or that there is none.
    protection_chosen: Signal<bool>,
    delivery: Signal<DeliveryChoice>,
    /// The time the message was scheduled for, of one taken from the outbox:
    /// it goes then again unless the writer chooses otherwise.
    schedule: Signal<Option<ScheduledSend>>,
}

impl PartialEq for ComposeFields {
    fn eq(&self, other: &Self) -> bool {
        self.rich_doc == other.rich_doc
    }
}

impl ComposeFields {
    fn new(
        sender: ComposeSender,
        quote: Option<Rc<Draft>>,
        initial_body: Option<&SharedString>,
        initial_to: &[Correspondent],
    ) -> Self {
        let original = quote.as_deref();
        let mut recipients = RecipientLists {
            to: original
                .map(|draft| draft.to.clone())
                .filter(|list| !list.is_empty())
                .unwrap_or_else(|| initial_to.to_vec()),
            cc: original.map(|draft| draft.cc.clone()).unwrap_or_default(),
            bcc: original.map(|draft| draft.bcc.clone()).unwrap_or_default(),
        };
        recipients.dedup();
        let show_cc = !recipients.cc.is_empty();
        let show_bcc = !recipients.bcc.is_empty();
        let initial_text = initial_body.map(SharedString::as_str);
        let rich_doc = RichDocSession::new(initial_text);
        let md_text = initial_text.unwrap_or_default().to_owned();
        let mut next_id = 1_u64;
        let attachments = original
            .map(|draft| {
                draft
                    .attachments
                    .iter()
                    .map(|att| {
                        let id = next_id;
                        next_id = next_id.wrapping_add(1);
                        AttachedFile {
                            id,
                            origin: if draft.forward_of.is_some() {
                                AttachmentOrigin::Forward
                            } else {
                                AttachmentOrigin::Reply
                            },
                            attachment: att.clone(),
                            lease: None,
                            source_address: None,
                        }
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();

        Self {
            sender: signal(sender),
            to_chips: signal(recipients.to),
            to_input: signal(String::new()),
            cc_chips: signal(recipients.cc),
            cc_input: signal(String::new()),
            bcc_chips: signal(recipients.bcc),
            bcc_input: signal(String::new()),
            show_cc: signal(show_cc),
            show_bcc: signal(show_bcc),
            meeting: signal(original.and_then(|draft| draft.invitation.clone())),
            meeting_source: signal(None),
            subject: signal(
                original
                    .map(|draft| draft.subject.clone())
                    .unwrap_or_default(),
            ),
            rich_doc,
            markdown: signal(md_text),
            attachments: signal(attachments),
            next_attachment_id: stored(next_id),
            priority: signal(None),
            request_receipt: signal(false),
            protection: signal(original.and_then(|draft| draft.protection)),
            protection_chosen: signal(false),
            delivery: signal(DeliveryChoice::default()),
            schedule: signal(None),
            quote: signal(quote),
            unsigned: signal(None),
            sealed: signal(false),
        }
    }

    fn from_snapshot(snap: &ComposeSnapshot) -> Self {
        Self {
            sender: signal(snap.sender.clone()),
            quote: signal(snap.prepared.quote.clone()),
            to_chips: signal(snap.to_chips.clone()),
            to_input: signal(snap.to_input.clone()),
            cc_chips: signal(snap.cc_chips.clone()),
            cc_input: signal(snap.cc_input.clone()),
            bcc_chips: signal(snap.bcc_chips.clone()),
            bcc_input: signal(snap.bcc_input.clone()),
            show_cc: signal(snap.show_cc),
            show_bcc: signal(snap.show_bcc),
            subject: signal(snap.subject.clone()),
            meeting: signal(snap.meeting.clone()),
            meeting_source: signal(snap.meeting_source),
            rich_doc: snap.rich_doc.clone(),
            markdown: signal(snap.markdown.clone()),
            attachments: signal(snap.attachments.clone()),
            next_attachment_id: stored(snap.next_attachment_id),
            priority: signal(snap.priority),
            request_receipt: signal(snap.request_receipt),
            protection: signal(snap.protection),
            protection_chosen: signal(snap.protection_chosen),
            delivery: signal(snap.delivery),
            schedule: signal(snap.schedule),
            unsigned: signal(snap.prepared.unsigned.clone()),
            sealed: signal(snap.sealed),
        }
    }

    fn recipients(&self) -> Recipients {
        Recipients {
            to: Row {
                chips: self.to_chips,
                input: self.to_input,
            },
            cc: Row {
                chips: self.cc_chips,
                input: self.cc_input,
            },
            bcc: Row {
                chips: self.bcc_chips,
                input: self.bcc_input,
            },
        }
    }
    fn build_draft(
        &self,
        compose: ComposeId,
        quote: Option<&Draft>,
        mode: EditorMode,
        action: Action,
    ) -> Result<(Draft, preflight::Review), Issue> {
        if quote.is_some_and(Store::quote_needs_sender) {
            return Err(Issue::ChooseQuoteSender);
        }
        let RecipientLists { to, cc, bcc } = self.recipients().for_draft(quote)?;
        if action.sends() && to.is_empty() && cc.is_empty() && bcc.is_empty() {
            return Err(Issue::NoRecipient);
        }

        let sender = self.sender.get_untracked();
        let mut draft = quote
            .cloned()
            .unwrap_or_else(|| new_draft(compose, sender.account));
        // The quote was made for another session when the message is edited
        // again.
        draft.compose = compose;
        draft.account = sender.account;
        draft.identity = Some(sender.identity);
        draft.to = to;
        draft.cc = cc;
        draft.bcc = bcc;
        draft.subject = self.subject.get_untracked();
        draft.invitation = self
            .meeting
            .get_untracked()
            .map(|invitation| meeting::prepare(invitation, &draft, sender.address.as_str(), action))
            .transpose()?;
        draft.priority = self.priority.get_untracked();
        draft.request_receipt = self.request_receipt.get_untracked();
        draft.protection = self.protection.get_untracked();
        self.delivery.get_untracked().apply(&mut draft);
        draft.attachments = self
            .attachments
            .with_untracked(|files| files.iter().map(|f| f.attachment.clone()).collect());

        let (entered_html, entered_text) = self.entered_body(mode);
        let review = if action.sends() {
            preflight::Review::for_message(&draft, &entered_text, &entered_html, quote)
        } else {
            preflight::Review::default()
        };
        apply_body_to_draft(&mut draft, &entered_text, &entered_html);
        Ok((draft, review))
    }

    fn entered_body(&self, mode: EditorMode) -> (String, String) {
        match mode {
            EditorMode::RichText => {
                if self.rich_doc.is_empty() {
                    (String::new(), String::new())
                } else {
                    (self.rich_doc.to_html(), self.rich_doc.to_plain_text())
                }
            }
            EditorMode::Markdown => {
                let md = self.markdown.get_untracked();
                if md.trim().is_empty() {
                    (String::new(), String::new())
                } else {
                    markdown_to_html_and_text(&md)
                }
            }
        }
    }
}

fn compose_surface(
    store: Store,
    session: ComposeSession,
    on_sent: impl Fn() + Copy + 'static,
) -> impl IntoElement {
    let extensions = ensure_extensions();
    let compose_id = session.compose.0;
    extensions.render_surface_with(
        SurfaceId::COMPOSE,
        move || ComposeContext {
            compose_id,
            account_id: None,
        },
        move || {
            let session = session.clone();
            dynamic(move || {
                session.revision.get();
                match session.prepared.get() {
                    None => view()
                        .flex_1()
                        .bg(ui::writing_surface)
                        .items_center()
                        .justify_center()
                        .child(ui::loading_state("compose.loading"))
                        .into_element(),
                    Some(Err(PrepareError::Recipients(issue))) => view()
                        .flex_1()
                        .bg(ui::writing_surface)
                        .items_center()
                        .justify_center()
                        .child(ui::inline_error(move || issue.text()))
                        .into_element(),
                    Some(Err(PrepareError::Load(_))) => {
                        let retry_session = session.clone();
                        view()
                            .flex_1()
                            .bg(ui::writing_surface)
                            .items_center()
                            .justify_center()
                            .child(ui::retry_state("compose.load_failed", move || {
                                retry_session.load(store);
                            }))
                            .into_element()
                    }
                    Some(Ok(prepared)) => {
                        let s = session.clone();
                        untracked(move || {
                            let restored = s.restored.with(Option::take);
                            let created = if let Some(snap) = restored {
                                // A send on its way began in an editor that
                                // is gone: Undo brings back this snapshot.
                                if let Some(cache) = s.cache
                                    && !s.busy.get_untracked()
                                {
                                    cache.snapshots.with(|map| map.remove(&compose_id));
                                }
                                Some(ComposeFields::from_snapshot(&snap))
                            } else {
                                prepared.senders.first().map(|default_sender| {
                                    let fields = ComposeFields::new(
                                        default_sender.clone(),
                                        prepared.quote.clone(),
                                        prepared.initial_body.as_ref(),
                                        &prepared.initial_to,
                                    );
                                    fields.unsigned.set(prepared.unsigned.clone());
                                    if let ComposeRequest::Edit(edited) = &*s.request.borrow() {
                                        editing::resume(store, &fields, edited);
                                        let draft = &edited.draft;
                                        // What a forward saved as a draft looks like: no header
                                        // of it names the original.
                                        fields.sealed.set(
                                            draft.protection.is_some_and(|option| option.encrypt)
                                                && draft.reply_of.is_none()
                                                && draft.forward_of.is_none()
                                                && (draft.text.is_some() || draft.html.is_some()),
                                        );
                                        if let crate::nav::ReviewSource::Meeting(source) =
                                            &edited.source
                                            && edited.draft.invitation.is_some()
                                        {
                                            fields.meeting_source.set(Some(*source));
                                        }
                                    }
                                    files::receive_handoff(&s, &fields);
                                    fields
                                })
                            };
                            match created {
                                Some(fields) => {
                                    s.active_fields.with(|slot| *slot = Some(fields.clone()));
                                    keep_work_on_teardown(s.clone());
                                    compose_editor_body(store, s, prepared, fields, on_sent)
                                        .into_element()
                                }
                                None => view()
                                    .flex_1()
                                    .bg(ui::writing_surface)
                                    .items_center()
                                    .justify_center()
                                    .child(ui::empty_state(
                                        "compose.no_sender",
                                        "compose.no_sender_hint",
                                    ))
                                    .into_element(),
                            }
                        })
                    }
                }
            })
        },
    )
}

/// Keeps the editor's work once it is taken down (another tab, a message
/// put to wait, a page shown over a phone's composer), for the next one to
/// start from. Made after the fields: an owner disposes what it made last
/// first and runs its own cleanups after everything it made, so only a
/// node made after them still finds the fields alive.
fn keep_work_on_teardown(session: ComposeSession) {
    effect(move || {
        let session = session.clone();
        cleanup(move || {
            // A closed tab has nobody to restore its work: skip the capture.
            if let Some(cache) = session.cache
                && !cache.is_open(session.compose.0)
            {
                return;
            }
            let Some(snapshot) = session.capture_snapshot() else {
                return;
            };
            let snapshot = Rc::new(snapshot);
            if let Some(cache) = session.cache {
                cache.save(session.compose.0, Rc::clone(&snapshot));
            }
            session.restored.try_with(|slot| *slot = Some(snapshot));
        });
    });
}

/// Keeps `flag` up for as long as a task runs, also one that is dropped with
/// the part of the page it was started from.
struct Held(Signal<bool>);

impl Held {
    fn new(flag: Signal<bool>) -> Self {
        flag.set(true);
        Self(flag)
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        self.0.try_set(false);
    }
}

fn compose_editor_body(
    store: Store,
    session: ComposeSession,
    prepared: Prepared,
    fields: ComposeFields,
    on_sent: impl Fn() + Copy + 'static,
) -> impl IntoElement {
    let extensions = ensure_extensions();
    let sender_for_ctx = fields.sender;
    let compose_ctx = move || ComposeContext {
        compose_id: session.compose.0,
        account_id: Some(sender_for_ctx.with(|s| s.account.get())),
    };
    let busy = session.busy;
    let requoting = signal(false);
    let catalog_open = signal(None);
    let editing_busy = signal(busy.get_untracked() || requoting.get_untracked());
    effect(move || editing_busy.set(busy.get() || requoting.get() || catalog_open.get().is_some()));
    let dirty = session.dirty;
    let pending = session.pending;
    let issue = session.issue;
    let importing = session.importing;
    let saved_notice = session.saved_notice;
    let editor_mode = session.editor_mode;
    let md_preview = session.md_preview;
    let selection_rev = session.selection_rev;
    let tab_title = session.title;
    let compose = session.compose;
    let quote = fields.quote;
    let cache = session.cache;
    let owner = cache.map_or_else(Owner::current, |cache| cache.owner_of(compose.0));
    let replies = replies::Replies::watch(store, compose, quote, session.reply_history, owner);
    let senders = sender_choices(store, prepared.senders);
    let sender = fields.sender;
    // The selected sender belongs to the writer's snapshot. Refreshing
    // the menu must never make a new delegated mailbox the active sender.
    let retired = computed(move || sender.with(|from| !store.sender_current(from)));

    // The writer sends the attachments although they could not be checked.
    // It holds until the message is edited or gets another file.
    let send_uninspected = signal(false);
    // What the writer lets leave unencrypted although it was made from an
    // encrypted message, until the message is edited.
    let accepted_plain = signal(None);
    let mark_dirty = move || {
        dirty.set(true);
        saved_notice.set(false);
        issue.set(None);
        send_uninspected.set(false);
        accepted_plain.set(None);
    };
    // Files that could not be attached stay named beside one that was. An
    // offer to send without the check goes: it was not about the new file.
    let file_added = move || {
        dirty.try_set(true);
        saved_notice.try_set(false);
        send_uninspected.try_set(false);
        if issue.with_untracked(|issue| matches!(issue, Some(Issue::Uninspected { .. }))) {
            issue.set(None);
        }
    };

    let was_encrypted = match &*session.request.borrow() {
        ComposeRequest::Edit(edited) => {
            Some(edited.draft.protection.is_some_and(|option| option.encrypt))
        }
        _ => None,
    };
    let security = Security::start(security::Parts {
        store,
        sender: fields.sender,
        recipients: fields.recipients(),
        quote,
        protection: fields.protection,
        chosen: fields.protection_chosen,
        sealed: fields.sealed,
        was_encrypted,
        busy: editing_busy,
        edit: mark_dirty,
    });
    let schedule = fields.schedule;
    // The time the message was scheduled for has passed: it goes at once.
    let lapsed = signal(false);
    effect(move || {
        let at = schedule.get().map(|schedule| schedule.at);
        lapsed.set(at.is_some_and(|at| !delivery::is_future(at)));
        if let Some(wait) = at.and_then(delivery::until) {
            spawn(async move {
                timer(wait).await;
                lapsed.set(true);
            });
        }
    });
    let planned = move || schedule.get().filter(|_| !lapsed.get());
    let waiting = session.waiting;
    let end_submission = move || {
        if let Some(cache) = cache {
            cache.finish(compose.0);
        }
        pending.try_set(None);
        busy.try_set(false);
        waiting.try_set(None);
    };

    let picker = signal(None);
    let schedule_open = signal(false);
    let templates_open = signal(false);
    let receipts = match &*session.request.borrow() {
        ComposeRequest::Edit(edited) => match &edited.source {
            crate::nav::ReviewSource::Receipts(rows, _) => Some((
                edited.draft.account,
                edited.mailbox,
                stored(Rc::clone(rows)),
            )),
            _ => None,
        },
        _ => None,
    };
    let originals_unavailable =
        move || receipts.is_some_and(|(id, epoch, _)| store.sender_epoch(id) != epoch);
    let receipts = receipts.map(|(id, _, sources)| (id, sources));
    let meeting = meeting::Control::new(
        fields.meeting,
        editing_busy,
        quote.with_untracked(|quote| {
            quote
                .as_ref()
                .is_none_or(|draft| draft.reply_of.is_none() && draft.forward_of.is_none())
        }),
        fields.meeting_source,
    );
    let fields_for_submit = fields.clone();
    let session_for_submit = session.clone();
    // Undo needs a place that opens the composer again.
    let undo_place = cache.and_then(|cache| Some((cache.nav?, cache)));
    let submit: Rc<dyn Fn(Action)> = Rc::new(move |action: Action| {
        if busy.get_untracked()
            || retired.get_untracked()
            || meeting.editing()
            || requoting.get_untracked()
            || picker.get_untracked().is_some()
            || importing.get_untracked()
        {
            return;
        }
        let mode = editor_mode.get_untracked();
        let (mut draft, mut review) = match quote.with_untracked(|quote| {
            fields_for_submit.build_draft(compose, quote.as_deref(), mode, action)
        }) {
            Ok(draft) => draft,
            Err(err) => {
                issue.set(Some(err));
                return;
            }
        };
        let policy = if action.sends() {
            let Some(policy) = store.recipient_policy(draft.account) else {
                issue.set(Some(Issue::SenderMissing));
                return;
            };
            review.external = policy.review_draft(&draft);
            Some(policy)
        } else {
            None
        };
        if let Some(cache) = cache
            && !cache.begin(compose.0, action)
        {
            return;
        }
        batch(|| {
            issue.set(None);
            saved_notice.set(false);
            busy.set(true);
            pending.set(Some(action));
        });
        let check = if accepted_plain.get_untracked() == Some(action) {
            None
        } else {
            security.check(action.sends())
        };
        let review_keys = draft
            .protection
            .filter(|_| !review.is_empty())
            .map(|option| (security.snapshot(action.sends()), option));
        let protection = fields_for_submit.protection;
        let sender = fields_for_submit.sender.get_untracked();
        let leases = fields_for_submit.attachments.with_untracked(|files| {
            files
                .iter()
                .filter_map(|file| file.lease.clone())
                .collect::<Vec<_>>()
        });
        let accepted = send_uninspected.get_untracked();
        let session = session_for_submit.clone();
        let submission = match action {
            Action::Send if undo_place.is_some() => Submission::SendWithUndo,
            _ => action.submission(),
        };
        store.run_operation(async move {
            // Submission outlives a mounted editor, including a standalone one.
            let mut leases = leases;
            let called_off = Rc::new(Cell::new(false));
            let wait_for = |wait| {
                waiting.try_set(Some(Waiting {
                    wait,
                    called_off: Rc::clone(&called_off),
                }));
            };
            let past = || matches!(action, Action::Schedule { at, .. } if !delivery::is_future(at));
            let stop = |problem: Issue| {
                batch(|| {
                    end_submission();
                    if let Some(cache) = cache {
                        cache.store_issue(compose.0, problem.clone());
                    }
                    issue.try_set(Some(problem));
                });
            };
            if past() {
                stop(Issue::SchedulePast);
                return;
            }
            if action.sends() {
                wait_for(Wait::Files);
                // Accepting followed a check in which no inspector blocked.
                let inspectors = (!accepted).then_some(extensions);
                let verdict = files::check_outgoing(
                    &mut draft.attachments,
                    store,
                    inspectors,
                    &mut leases,
                    &called_off,
                )
                .await;
                if called_off.get() {
                    return;
                }
                match verdict {
                    Ok(Outgoing::Stopped) => return,
                    Ok(Outgoing::Clear) => {}
                    // The check before the leave asked about these already.
                    Ok(Outgoing::Risky(_)) if accepted => {}
                    Ok(Outgoing::Risky(names)) => {
                        waiting.try_set(None);
                        if !files::confirm_risk(&names).await {
                            end_submission();
                            return;
                        }
                    }
                    Ok(Outgoing::Uninspected { names, risky }) => {
                        // Sent without the check, nothing tells of these.
                        waiting.try_set(None);
                        if let Some(risky) = risky
                            && !files::confirm_risk(&risky).await
                        {
                            end_submission();
                            return;
                        }
                        stop(Issue::Uninspected { action, names });
                        return;
                    }
                    Err(problem) => {
                        stop(problem);
                        return;
                    }
                }
                // The checks and the question took their time.
                if past() {
                    stop(Issue::SchedulePast);
                    return;
                }
            }

            // Only the copy to save is encrypted, by no choice of the writer.
            let mut sealed = false;
            if let Some(check) = check {
                wait_for(Wait::Keys);
                let verdict = check.run().await;
                if called_off.get() {
                    return;
                }
                match verdict {
                    Verdict::AsWritten => {}
                    Verdict::Advised(advised) => {
                        draft.protection = Some(advised);
                        protection.try_set(Some(advised));
                    }
                    Verdict::Sealed(sealing) => {
                        draft.protection = Some(sealing);
                        sealed = true;
                    }
                    Verdict::Exposes(error) => {
                        stop(Issue::Unchecked {
                            action,
                            detail: error.map(|error| error.text().into()),
                        });
                        return;
                    }
                }
            }
            let current = store.compose_senders().await;
            if called_off.get() {
                return;
            }
            match current {
                Ok(current) if current.contains(&sender) => {}
                Ok(current) => {
                    senders.try_set(current);
                    stop(Issue::SenderMissing);
                    return;
                }
                Err(error) => {
                    end_submission();
                    store.report("compose.sender_check_failed", error);
                    return;
                }
            }
            if let Some((keys, option)) = review_keys {
                wait_for(Wait::Keys);
                let blocked = keys.blocker(option).await;
                if called_off.get() {
                    return;
                }
                if let Some(reason) = blocked {
                    stop(Issue::Protection(reason.into()));
                    return;
                }
            }
            if !review.is_empty() {
                if let Some(invitation) = &draft.invitation {
                    review.conflict = meeting.conflict(store, invitation).await;
                    if called_off.get() {
                        return;
                    }
                }
                waiting.try_set(None);
                if !review.confirm(store, &sender, action).await {
                    end_submission();
                    return;
                }
            }
            if past() {
                stop(Issue::SchedulePast);
                return;
            }
            if !store.sender_current(&sender) {
                stop(Issue::MailboxChanged);
                return;
            }
            // Leave even a queued draft save untouched when the writer
            // decides to consult the other answer or keep working.
            let activity = if action.sends()
                && let Some(source) = store.reply_source(compose, draft.reply_of)
            {
                wait_for(Wait::Replies);
                let reviewed = replies
                    .review(store, source, draft.account, waiting, &called_off)
                    .await;
                if called_off.get() {
                    return;
                }
                match reviewed {
                    Ok(replies::Review::Send(activity)) => activity,
                    Ok(replies::Review::Keep) => {
                        end_submission();
                        return;
                    }
                    Err(_) => {
                        stop(Issue::ReplyReview("compose.replies.unavailable"));
                        return;
                    }
                }
            } else {
                None
            };
            if past() {
                stop(Issue::SchedulePast);
                return;
            }
            // One still being saved would arrive after the message is gone.
            wait_for(Wait::Draft);
            if store.withdraw_draft_saves(compose, &sender).await {
                if let Some(cache) = cache {
                    cache.mark_dirty(compose.0);
                }
                dirty.try_set(true);
            }
            if called_off.get() {
                return;
            }
            waiting.try_set(None);

            if let Some(invite) = &draft.invitation
                && let Err(problem) = meeting::check_time(invite, action)
            {
                stop(problem);
                return;
            }
            let protected = draft.protection.is_some();
            if submission != Submission::SaveDraft
                && let ComposeRequest::Edit(edited) = &*session.request.borrow()
                && let crate::nav::ReviewSource::Receipts(_, Some(track)) = &edited.source
                && edited.draft.account == sender.account
                && edited.mailbox == sender.mailbox
            {
                store.start_claim_delivery(track.clone(), &draft, &sender);
            }
            let result = store
                .queue_composition(draft, submission, &sender, policy.as_ref(), activity)
                .await;
            if result.is_err() && submission != Submission::SaveDraft {
                store.abort_claim_delivery(compose);
            }
            drop(leases);
            batch(|| {
                end_submission();
                match result {
                    Ok(()) => match action {
                        Action::Send | Action::Schedule { .. } => {
                            if submission == Submission::SendWithUndo
                                && let Some((nav, cache)) = undo_place
                            {
                                editing::offer_undo(store, nav, cache, &session);
                            }
                            dirty.try_set(false);
                            on_sent();
                        }
                        Action::Save => {
                            dirty.try_set(false);
                            if let Some(cache) = cache {
                                cache.mark_clean(compose.0);
                            }
                            saved_notice.try_set(true);
                        }
                    },
                    Err(Message::Label("compose.replies.changed")) => {
                        let problem = Issue::ReplyReview("compose.replies.changed");
                        if let Some(cache) = cache {
                            cache.store_issue(compose.0, problem.clone());
                        }
                        issue.try_set(Some(problem));
                    }
                    Err(error) if protected => {
                        let problem = if sealed {
                            log::warn!("the draft could not be encrypted: {}", error.text());
                            Issue::Unchecked {
                                action,
                                detail: None,
                            }
                        } else {
                            Issue::Protection(error.text().into())
                        };
                        if let Some(cache) = cache {
                            cache.store_issue(compose.0, problem.clone());
                        }
                        issue.try_set(Some(problem));
                    }
                    Err(error) => {
                        let title = match action {
                            Action::Save => "notifications.save_draft",
                            Action::Send => "notifications.send_message",
                            Action::Schedule { .. } => "compose.schedule.failed",
                        };
                        store.report(title, error);
                    }
                }
            });
        });
    });

    let schedule_submit = Rc::clone(&submit);
    let schedule_confirm = move |at, server_hold| {
        // One stopped by a question goes on to the time chosen last.
        if schedule.get_untracked().is_some() {
            schedule.set(Some(ScheduledSend { at, server_hold }));
        }
        schedule_submit(Action::Schedule { at, server_hold });
    };
    let unschedule = move || {
        schedule.set(None);
        mark_dirty();
    };
    let schedule_label = move || match planned() {
        Some(ScheduledSend { at, .. }) => nsh_core::t!(
            "compose.schedule.at",
            time = ui::short_message_date(at).unwrap_or_default()
        ),
        None => nsh_core::t!("compose.schedule.open"),
    };
    let unavailable =
        move || retired.get() || editing_busy.get() || picker.get().is_some() || importing.get();
    let letters_only = move || unavailable() || meeting.active();

    let attachments_sig = fields.attachments;
    let next_attachment_id = fields.next_attachment_id;
    if let Some(cache) = cache {
        effect(move || {
            let _ = cache.imports_changed.get();
            let outcomes = cache.take_imports(compose.0);
            if outcomes.is_empty() {
                return;
            }
            apply_imports(
                outcomes,
                attachments_sig,
                next_attachment_id,
                issue,
                file_added,
            );
        });
    }
    let open_catalog = move |source| {
        if !untracked(unavailable)
            && (source != files::Catalog::Receipts || !untracked(originals_unavailable))
        {
            batch(|| {
                importing.set(true);
                catalog_open.set(Some(source));
            });
        }
    };
    effect(move || {
        if let Some(source) = catalog_open.get()
            && (retired.get() || source == files::Catalog::Receipts && originals_unavailable())
        {
            batch(|| {
                catalog_open.set(None);
                importing.set(false);
            });
        }
    });
    let catalog = files::picker(catalog_open, &session, &fields, send_uninspected, receipts);
    let attach_files = move || {
        if busy.get_untracked() || requoting.get_untracked() || importing.get_untracked() {
            return;
        }
        let dialog = file_dialog().title(nsh_core::t!("compose.attach"));
        if let Some(cache) = cache {
            cache.pick_imports(compose.0, dialog, store);
            return;
        }
        importing.set(true);
        spawn(async move {
            let Ok(paths) = dialog.open_files().await else {
                importing.try_set(false);
                return;
            };
            if !paths.is_empty() {
                forget_file_problems(issue);
            }
            for file in PickedFile::all(paths) {
                let outcome = read_import(file, store).await;
                apply_imports(
                    vec![outcome],
                    attachments_sig,
                    next_attachment_id,
                    issue,
                    file_added,
                );
            }
            importing.try_set(false);
        });
    };

    let rich_for_mode = stored(fields.rich_doc.clone());
    let md_for_mode = fields.markdown;
    let switch_mode = move |next: EditorMode| {
        let current = editor_mode.get_untracked();
        if current == next {
            return;
        }
        match (current, next) {
            (EditorMode::RichText, EditorMode::Markdown) => {
                let md = rich_for_mode.with(|rich| rich.to_markdown());
                md_for_mode.set(md);
            }
            (EditorMode::Markdown, EditorMode::RichText) => {
                let md = md_for_mode.get_untracked();
                rich_for_mode.with(|rich| rich.load_markdown(&md));
                selection_rev.update(|r| *r = r.wrapping_add(1));
            }
            _ => {}
        }
        editor_mode.set(next);
    };

    let options = Options::start(
        store,
        fields.sender,
        fields.delivery,
        editing_busy,
        mark_dirty,
    );
    let new_merge = || {
        Merge::new(
            store,
            extensions,
            fields.sender.get_untracked(),
            fields.protection.get_untracked(),
        )
    };
    let merge = match cache {
        Some(cache) => cache.merge(compose.0, new_merge),
        None => new_merge(),
    };
    merge.follow_draft(fields.sender, fields.protection);

    let priority_sig = fields.priority;
    let receipt_sig = fields.request_receipt;
    let priority_label = move || match priority_sig.get() {
        Some(Priority::High) => nsh_core::t!("compose.priority.high"),
        Some(Priority::Low) => nsh_core::t!("compose.priority.low"),
        None => nsh_core::t!("compose.priority.normal"),
    };
    let priority_items = move || {
        let choice = move |label: &'static str, priority: Option<Priority>| {
            ui::check_menu_item(
                tr(label),
                move || priority_sig.get() == priority,
                move || {
                    priority_sig.set(priority);
                    mark_dirty();
                },
            )
            .disabled(editing_busy)
            .into_element()
        };
        let mut items = vec![
            choice("compose.priority.normal", None),
            choice("compose.priority.high", Some(Priority::High)),
            choice("compose.priority.low", Some(Priority::Low)),
            ui::menu_separator().into_element(),
            ui::check_menu_item(
                tr("compose.request_receipt"),
                move || receipt_sig.get(),
                move || {
                    receipt_sig.update(|v| *v = !*v);
                    mark_dirty();
                },
            )
            .disabled(editing_busy)
            .into_element(),
        ];
        items.extend(options.items());
        items
    };
    let preview_label = move || {
        if md_preview.get() {
            nsh_core::t!("compose.markdown.hide_preview")
        } else {
            nsh_core::t!("compose.markdown.show_preview")
        }
    };
    let toggle_preview = move || md_preview.update(|open| *open = !*open);
    let protection = fields.protection;

    let issue_submit = Rc::clone(&submit);
    let send_submit = Rc::clone(&submit);
    let send_button = move || {
        let submit = Rc::clone(&send_submit);
        ui::sized_icon_label_button(Variant::Primary, ButtonSize::Sm, Icon::Send, move || {
            SharedString::from(if planned().is_some() {
                nsh_core::t!("compose.schedule.confirm")
            } else {
                nsh_core::t!("compose.send")
            })
        })
        .busy(move || match pending.get() {
            Some(Action::Send) => true,
            Some(Action::Schedule { .. }) => planned().is_some(),
            _ => false,
        })
        .disabled(unavailable)
        .on_press(move || match untracked(planned) {
            Some(ScheduledSend { at, server_hold }) if delivery::is_future(at) => {
                submit(Action::Schedule { at, server_hold });
            }
            // It passed this moment: say so before anything goes out.
            Some(_) => lapsed.set(true),
            None => submit(Action::Send),
        })
    };
    let attach_button = move || {
        let desktop = is_desktop();
        let trigger = if desktop {
            ui::menu_trigger(
                ButtonSize::Sm,
                Icon::ChevronDown,
                tr("compose.files.source"),
            )
        } else {
            ui::menu_trigger(
                ButtonSize::Md,
                Icon::Paperclip,
                tr("compose.add_attachment"),
            )
            .min_h(px(48.0))
            .min_w(px(48.0))
        };
        view()
            .flex_row()
            .items_center()
            .child(desktop.then(|| {
                ui::sized_icon_label_button(
                    Variant::Ghost,
                    ButtonSize::Sm,
                    Icon::Paperclip,
                    tr("compose.add_attachment"),
                )
                .disabled(unavailable)
                .on_press(attach_files)
            }))
            .child(
                ui::menu(trigger.test_id("compose-attachment-source"), false)
                    .children(receipts.map(|_| {
                        ui::menu_item(
                            Some(Icon::FileText),
                            tr("office.originals.action"),
                            move || open_catalog(files::Catalog::Receipts),
                        )
                        .test_id("compose-claim-files")
                        .disabled(move || unavailable() || originals_unavailable())
                    }))
                    .child(
                        ui::menu_item(
                            Some(Icon::Paperclip),
                            tr("compose.files.device"),
                            attach_files,
                        )
                        .disabled(unavailable),
                    )
                    .child(
                        ui::menu_item(
                            Some(Icon::FileText),
                            tr("compose.files.center"),
                            move || open_catalog(files::Catalog::All),
                        )
                        .test_id("compose-attachment-center")
                        .disabled(unavailable),
                    ),
            )
    };
    let saved_label = move || {
        when(saved_notice, || {
            text(tr("compose.draft_saved_inline"))
                .text_xs()
                .text_color(move || nsh_base::theme().muted_foreground)
        })
    };
    let toolbar_bar = || {
        view()
            .flex_row()
            .items_center()
            .gap_2()
            .px_5()
            .py_2()
            .border_b(px(1.0))
            .border_color(move || nsh_base::theme().border)
            .bg(ui::writing_surface)
    };

    let wide_send = send_button.clone();
    let wide_submit = Rc::clone(&submit);
    let wide_toolbar = move || {
        let submit = Rc::clone(&wide_submit);
        toolbar_bar()
            .flex_wrap()
            .justify_between()
            .child(
                view()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(wide_send())
                    .child(
                        ui::sized_icon_label_button(
                            Variant::Outline,
                            ButtonSize::Sm,
                            Icon::Clock,
                            move || SharedString::from(schedule_label()),
                        )
                        .busy(move || matches!(pending.get(), Some(Action::Schedule { .. })))
                        .disabled(unavailable)
                        .on_press(move || schedule_open.set(true)),
                    )
                    .child(
                        ui::sized_icon_label_button(
                            Variant::Outline,
                            ButtonSize::Sm,
                            Icon::Drafts,
                            tr("compose.save"),
                        )
                        .busy(move || pending.get() == Some(Action::Save))
                        .disabled(unavailable)
                        .on_press(move || submit(Action::Save)),
                    )
                    .child(attach_button())
                    .child(saved_label()),
            )
            .child(
                view()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(extensions.render_slot_with(SlotId::ComposeToolbar, compose_ctx))
                    .child(meeting.add_button(false))
                    .child(
                        ui::sized_icon_label_button(
                            Variant::Ghost,
                            ButtonSize::Sm,
                            Icon::FileText,
                            tr("compose.templates.open"),
                        )
                        .disabled(letters_only)
                        .on_press(move || templates_open.set(true)),
                    )
                    .child(
                        ui::sized_icon_label_button(
                            Variant::Ghost,
                            ButtonSize::Sm,
                            Icon::Users,
                            tr("compose.merge.open"),
                        )
                        .disabled(letters_only)
                        .on_press(move || merge.show()),
                    )
                    .child(ui::filter_bar(
                        vec![
                            FilterTab {
                                value: EditorMode::RichText,
                                label: "compose.mode.rich_text",
                                count: None,
                            },
                            FilterTab {
                                value: EditorMode::Markdown,
                                label: "compose.mode.markdown",
                                count: None,
                            },
                        ],
                        ButtonSize::Sm,
                        move || editor_mode.get(),
                        switch_mode,
                    ))
                    .child(when(
                        move || editor_mode.get() == EditorMode::Markdown,
                        move || {
                            ui::sized_icon_label_button(
                                Variant::Ghost,
                                ButtonSize::Sm,
                                Icon::Eye,
                                preview_label,
                            )
                            .on_press(toggle_preview)
                        },
                    ))
                    .child(
                        ui::trailing_menu(ui::menu_button(
                            ButtonSize::Sm,
                            priority_label,
                            tr("compose.priority"),
                        ))
                        .children(priority_items()),
                    ),
            )
    };

    // One row on a phone, whose height the message needs: what is not
    // pressed for every message waits in the menu. Extensions draw controls
    // of their own, which no menu can hold: theirs go in the scroll view.
    let compact_toolbar = move || {
        let submit = Rc::clone(&submit);
        let mode_item = move |label: &'static str, mode: EditorMode| {
            ui::check_menu_item(
                tr(label),
                move || editor_mode.get() == mode,
                move || switch_mode(mode),
            )
        };
        toolbar_bar()
            .child(send_button())
            .child(attach_button())
            .child(
                view()
                    .flex_1()
                    .min_w(px(0.0))
                    .items_end()
                    .child(saved_label()),
            )
            .child(
                ui::trailing_menu(ui::menu_trigger(
                    ButtonSize::Sm,
                    Icon::More,
                    tr("compose.more_actions"),
                ))
                .child(
                    ui::menu_item(Some(Icon::Clock), schedule_label, move || {
                        schedule_open.set(true);
                    })
                    .disabled(unavailable),
                )
                .child(
                    ui::menu_item(Some(Icon::Drafts), tr("compose.save"), move || {
                        submit(Action::Save);
                    })
                    .disabled(unavailable),
                )
                .child(meeting.add_button(true))
                .child(
                    ui::menu_item(
                        Some(Icon::FileText),
                        tr("compose.templates.open"),
                        move || templates_open.set(true),
                    )
                    .disabled(letters_only),
                )
                .child(
                    ui::menu_item(Some(Icon::Users), tr("compose.merge.open"), move || {
                        merge.show();
                    })
                    .disabled(letters_only),
                )
                .child(ui::menu_separator())
                .child(delivery::protection_submenu(
                    protection,
                    editing_busy,
                    move || security.chose(),
                ))
                .child(ui::submenu(
                    Some(Icon::Settings),
                    tr("compose.priority"),
                    priority_items,
                ))
                .child(ui::menu_separator())
                .child(mode_item("compose.mode.rich_text", EditorMode::RichText))
                .child(mode_item("compose.mode.markdown", EditorMode::Markdown))
                .child(when(
                    move || editor_mode.get() == EditorMode::Markdown,
                    move || ui::menu_item(Some(Icon::Eye), preview_label, toggle_preview),
                )),
            )
    };

    let requote = match &*session.request.borrow() {
        // Only a quote that was found apart from the text can be made again.
        ComposeRequest::Edit(edited) if edited.draft.html.is_some() => {
            let draft = &edited.draft;
            draft
                .forward_of
                .map(|message| (message, QuoteKind::ForwardInline))
                .or(draft.reply_of.map(|message| (message, QuoteKind::Reply)))
        }
        ComposeRequest::Reply(message, _) => Some((*message, QuoteKind::Reply)),
        ComposeRequest::ReplyAll(message, _) => Some((*message, QuoteKind::ReplyAll)),
        ComposeRequest::Forward(message) => Some((*message, QuoteKind::ForwardInline)),
        _ => None,
    };
    // The quote of a message edited again may hold its writer's signature.
    let resigned = stored(match &*session.request.borrow() {
        ComposeRequest::Edit(edited) => edited
            .unsigned
            .clone()
            .map(|unsigned| (Rc::clone(&edited.draft), unsigned)),
        _ => None,
    });
    let choosing_sender = computed(move || {
        retired.get() || quote.with(|draft| draft.as_deref().is_some_and(Store::quote_needs_sender))
    });
    let unsigned_quote = fields.unsigned;
    let change_sender = move |next: ComposeSender| {
        let mut refreshed = resigned.with(|quotes| {
            quotes.as_ref().map(|(written, unsigned)| {
                if written.identity == Some(next.identity)
                    && written
                        .expected_sender
                        .as_deref()
                        .is_none_or(|address| address == next.address.as_str())
                {
                    Rc::clone(written)
                } else {
                    Rc::clone(unsigned)
                }
            })
        });
        let let_go = quote.with_untracked(|current| {
            current
                .as_ref()
                .is_some_and(|current| current.reply_of.or(current.forward_of).is_none())
        });
        // An answer that let go of its original is not quoted again: for
        // another sender it only loses the last one's signature here.
        if refreshed.is_none()
            && let_go
            && sender.with_untracked(|from| {
                from.identity != next.identity || from.address != next.address
            })
            && let Some(body) = unsigned_quote.get_untracked()
        {
            refreshed = quote.get_untracked().map(|mut draft| {
                let bare = Rc::make_mut(&mut draft);
                bare.text = Some(body.text.clone());
                bare.html = Some(body.html.clone());
                draft
            });
        }
        // Nor does another stored quote bring the links back.
        if let Some(draft) = &mut refreshed
            && let_go
            && draft.reply_of.or(draft.forward_of).is_some()
        {
            let draft = Rc::make_mut(draft);
            draft.reply_of = None;
            draft.forward_of = None;
        }
        batch(|| {
            if refreshed.is_some() {
                quote.set(refreshed);
            }
            sender.set(next);
            mark_dirty();
        });
    };
    // A pick outlives the menu row that was pressed, which goes as the menu
    // closes, and belongs to the editor.
    let editor = Owner::current();
    let links = sender::Links {
        quote,
        sealed: fields.sealed,
        files: attachments_sig,
        // Once the original is gone, a new answer counts as one to encrypted mail.
        doubts: was_encrypted.unwrap_or(true),
    };
    let select_sender = move |next: ComposeSender| {
        if editing_busy.get_untracked()
            || !store.sender_current(&next)
            || !choosing_sender.get_untracked() && sender.with_untracked(|current| *current == next)
        {
            return;
        }
        let rebind = retired.get_untracked();
        let sources = attachments_sig.with_untracked(|files| files::source_summary(files));
        // A quote that let go of its original has nothing to be made from.
        let linked = move |(message, _): &(fluxmail_proto::MessageId, QuoteKind)| {
            quote.with_untracked(|draft| {
                draft
                    .as_ref()
                    .is_none_or(|draft| draft.forward_of.or(draft.reply_of) == Some(*message))
            })
        };
        if !rebind && sources.is_none() && requote.filter(linked).is_none() {
            change_sender(next);
            return;
        }
        let held = Held::new(requoting);
        let pick = async move {
            let _held = held;
            let gone = if rebind {
                let Some(gone) = sender::rebind(store, &next, links, sources.as_deref()).await
                else {
                    return;
                };
                gone
            } else {
                if let Some(sources) = sources
                    && !files::confirm_sender(store, &next, sources).await
                {
                    return;
                }
                BTreeSet::new()
            };
            let current = || store.sender_current(&next) && (rebind || !retired.get_untracked());
            if !current() {
                return;
            }
            let requote = requote
                .filter(linked)
                .filter(|(message, _)| !gone.contains(message));
            let Some((message, kind)) = requote else {
                batch(|| {
                    if rebind {
                        // Saving under a new target must not replace or
                        // discard a draft from the old mailbox.
                        store.adopt_draft(compose, None);
                        sender::let_go(links, &next, &gone);
                    }
                    change_sender(next);
                });
                return;
            };
            let signature = next.identity;
            let result = async {
                let check_source = store.draft_read();
                let mut request = quote_request(store, message, kind, compose).await?;
                request.signature_identity = Some(signature);
                let (draft, unsigned) = store.quoted_draft(request).await?;
                check_source(&draft)?;
                Ok::<_, Message>((draft, unsigned))
            }
            .await;
            if !current() {
                return;
            }
            match result {
                Ok((mut refreshed, unsigned)) => batch(|| {
                    if rebind {
                        store.adopt_draft(compose, None);
                        sender::let_go(links, &next, &gone);
                    }
                    unsigned_quote.set(unsigned.map(Rc::new));
                    // Only the signature was requested above. The choice is
                    // explicit even when it happens to be the sole default.
                    if Store::quote_needs_sender(&refreshed) {
                        refreshed.identity = Some(next.identity);
                        refreshed.expected_sender = Some(next.address.to_string());
                    }
                    quote.set(Some(Rc::new(refreshed)));
                    sender.set(next);
                    mark_dirty();
                }),
                Err(error) => store.report("compose.sender_refresh_failed", error),
            }
        };
        editor.run(|| {
            spawn(pick);
        });
    };
    let sender_row = move || {
        sender_header_row(
            store,
            sender,
            senders,
            move || choosing_sender.get(),
            editing_busy,
            select_sender,
        )
    };

    let recipients = fields.recipients();
    let (show_cc, show_bcc) = (fields.show_cc, fields.show_bcc);
    let landing = session.landing;
    let recipient_rows = move || {
        recipients.editor(
            store,
            sender,
            RecipientSession {
                quote,
                meeting,
                show_cc,
                show_bcc,
                busy: editing_busy,
                picker,
                edit: mark_dirty,
                issue,
                landing,
            },
        )
    };

    let subject_sig = fields.subject;
    let subject_row = move || {
        ui::compose_header_row(
            tr("compose.subject"),
            ui::inline_header_input(
                subject_sig,
                "compose.subject",
                None,
                move || editing_busy.get(),
                move |next| {
                    subject_sig.set(next.clone());
                    let trimmed = next.trim();
                    tab_title
                        .set((!trimmed.is_empty()).then(|| SharedString::from(trimmed.to_owned())));
                    mark_dirty();
                },
                || {},
            ),
            None,
        )
    };

    let previews = files::previews(store, attachments_sig);
    let attachment_bar = move || {
        when(
            move || attachments_sig.with(|list| !list.is_empty()),
            move || {
                view()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .px_5()
                    .py_2()
                    .border_b(px(1.0))
                    .border_color(move || nsh_base::theme().border)
                    .bg(move || nsh_base::theme().sidebar.opacity(0.6))
                    .child(each(
                        move || attachments_sig.get(),
                        |file: &AttachedFile| file.id,
                        move |file, _| {
                            let (file_id, name, size, removable) = file.with_untracked(|f| {
                                (
                                    f.id,
                                    SharedString::from(f.attachment.name.clone()),
                                    attachment_size(&f.attachment),
                                    f.removable(),
                                )
                            });
                            let size_label = size.map_or_else(
                                || nsh_core::t!("compose.attachment_quoted"),
                                format_file_size,
                            );
                            ui::attachment_chip(
                                name,
                                size_label.into(),
                                removable,
                                move || editing_busy.get(),
                                move || files::preview(previews, attachments_sig, file_id),
                                move || {
                                    attachments_sig
                                        .update(|list| list.retain(|it| it.id != file_id));
                                    mark_dirty();
                                },
                            )
                        },
                    ))
            },
        )
    };

    let risky_attachments = computed(move || {
        attachments_sig.with(|list| {
            let mut count = 0_usize;
            let mut removable = Vec::new();
            for file in list {
                if is_outgoing_attachment_risky(file) {
                    count += 1;
                    if file.removable() {
                        removable.push(file.id);
                    }
                }
            }
            (count, removable)
        })
    });
    let attachment_security_bar = move || {
        when(
            move || risky_attachments.with(|(count, _)| *count > 0),
            move || {
                view()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .px_5()
                    .py_2()
                    .border_b(px(1.0))
                    .border_color(move || nsh_base::theme().destructive.opacity(0.35))
                    .bg(move || nsh_base::theme().destructive.opacity(0.07))
                    .child(
                        view()
                            .flex_1()
                            .min_w(px(0.0))
                            .flex_row()
                            .items_center()
                            .gap_2()
                            .child(
                                ui::icon(Icon::ShieldAlert, ui::IconSize::Sm)
                                    .text_color(move || nsh_base::theme().destructive),
                            )
                            .child(
                                text(move || {
                                    let count = risky_attachments.with(|(count, _)| *count);
                                    nsh_core::t!(
                                        "compose.attachment_security_warning",
                                        count = count
                                    )
                                })
                                .flex_1()
                                .min_w(px(0.0))
                                .text_xs()
                                .text_color(move || nsh_base::theme().popover_foreground),
                            ),
                    )
                    .child(
                        ui::sized_button(
                            Variant::Danger,
                            ButtonSize::Xs,
                            tr("compose.attachment_strip_risky"),
                        )
                        .disabled(move || {
                            editing_busy.get() || risky_attachments.with(|(_, ids)| ids.is_empty())
                        })
                        .on_press(move || {
                            risky_attachments.with_untracked(|(_, ids)| {
                                attachments_sig
                                    .update(|list| list.retain(|f| !ids.contains(&f.id)));
                            });
                            mark_dirty();
                        }),
                    )
            },
        )
    };

    let rich_doc = fields.rich_doc.clone();
    let md_sig = fields.markdown;
    let editor_area = move |height: BodyHeight| {
        let rich_doc = rich_doc.clone();
        // A pane shares its height out; in the scroll view every part is as
        // tall as its content, and the text takes what is left.
        let part = move || match height {
            BodyHeight::Pane => view().flex_1().min_h(px(0.0)),
            BodyHeight::Flow(_) => view().flex_grow(1.0),
        };
        dynamic(move || match editor_mode.get() {
            EditorMode::RichText => part()
                .child(ui::format_toolbar(
                    rich_doc.clone(),
                    selection_rev,
                    move || editing_busy.get(),
                ))
                .child(part().child(ui::rich_text_editor(
                    rich_doc.clone(),
                    height,
                    Landing::Body.take(landing),
                    tr("compose.body_placeholder"),
                    move || !editing_busy.get(),
                    mark_dirty,
                    move || selection_rev.update(|r| *r = r.wrapping_add(1)),
                )))
                .into_element(),
            EditorMode::Markdown => {
                let beside = height == BodyHeight::Pane;
                part()
                    .when(beside, |area| area.flex_row())
                    .child(part().min_w(px(0.0)).child(ui::markdown_source_editor(
                        md_sig,
                        height,
                        tr("compose.markdown.placeholder"),
                        move || editing_busy.get(),
                        mark_dirty,
                    )))
                    .child(when(md_preview, move || {
                        let preview = if beside {
                            part().min_w(px(0.0)).border_l(px(1.0))
                        } else {
                            view().border_t(px(1.0))
                        };
                        preview
                            .border_color(move || nsh_base::theme().border)
                            .bg(move || nsh_base::theme().sidebar.opacity(0.4))
                            .child(ui::markdown_preview(height, move || md_sig.get()))
                    }))
                    .into_element()
            }
        })
    };

    let protection_chosen = fields.protection_chosen;
    let template_context = templates::Context {
        store,
        compose,
        fields,
        editor_mode,
        selection_rev,
        tab_title,
        mark_dirty,
    };
    let schedule_dialog = delivery::schedule_dialog(
        schedule_open,
        move || options.hold_limit(),
        schedule,
        schedule_confirm,
        unschedule,
    );
    // Said where the button alone does not: that the time passed, and on a
    // phone, whose control for it is in a menu, when the message goes.
    let schedule_note = move || {
        when(
            move || schedule.get().is_some() && (lapsed.get() || ui::is_cramped()),
            move || {
                view()
                    .px_5()
                    .py_2()
                    .border_b(px(1.0))
                    .border_color(move || nsh_base::theme().border)
                    .child(
                        text(move || {
                            let time = schedule
                                .get()
                                .and_then(|schedule| ui::short_message_date(schedule.at));
                            let time = time.unwrap_or_default();
                            if lapsed.get() {
                                nsh_core::t!("compose.schedule.passed", time = time)
                            } else {
                                nsh_core::t!("compose.schedule.at", time = time)
                            }
                        })
                        .text_xs()
                        .text_color(move || nsh_base::theme().muted_foreground)
                        .role(AccessibilityRole::Status),
                    )
            },
        )
    };
    let attached_size = move || {
        attachments_sig.with(|files| {
            files
                .iter()
                .filter_map(|file| attachment_size(&file.attachment))
                .fold(0_u64, u64::saturating_add)
        })
    };
    let template_dialog = templates::dialog(templates_open, template_context);

    // Recipient problems sit under the address fields. Delivery problems
    // sit below the attachments.
    let importing_band = move || {
        when(importing, || {
            view()
                .flex_row()
                .items_center()
                .gap_2()
                .px_5()
                .py_2()
                .border_b(px(1.0))
                .border_color(move || nsh_base::theme().border)
                .bg(move || nsh_base::theme().sidebar.opacity(0.6))
                .child(
                    text(tr("compose.importing"))
                        .text_xs()
                        .text_color(move || nsh_base::theme().muted_foreground),
                )
        })
    };

    // Said only once it takes a moment: most waits end before they are read.
    let waits = computed(move || waiting.with(Option::is_some));
    let waits_long = signal(false);
    effect(move || {
        waits_long.set(false);
        if waits.get() {
            // Dropped when the wait ends first.
            spawn(async move {
                timer(PATIENCE).await;
                waits_long.set(true);
            });
        }
    });
    let waiting_band = move || {
        when(waits_long, move || {
            view()
                .flex_row()
                .items_center()
                .gap_2()
                .px_5()
                .py_2()
                .border_b(px(1.0))
                .border_color(move || nsh_base::theme().border)
                .bg(move || nsh_base::theme().sidebar.opacity(0.6))
                .child(
                    text(move || {
                        match waiting.with(|waiting| waiting.as_ref().map(|waiting| waiting.wait)) {
                            Some(Wait::Files) => nsh_core::t!("compose.waiting.files"),
                            Some(Wait::Replies) => nsh_core::t!("compose.waiting.replies"),
                            Some(Wait::Draft) => nsh_core::t!("compose.waiting.draft"),
                            _ => nsh_core::t!("compose.security.checking"),
                        }
                    })
                    .flex_1()
                    .min_w(px(0.0))
                    .text_xs()
                    .text_color(move || nsh_base::theme().muted_foreground)
                    .role(AccessibilityRole::Status),
                )
                .child(
                    ui::sized_button(Variant::Outline, ButtonSize::Xs, move || {
                        SharedString::from(if pending.get() == Some(Action::Save) {
                            nsh_core::t!("compose.waiting.stop_saving")
                        } else {
                            nsh_core::t!("compose.waiting.stop")
                        })
                    })
                    .on_press(move || {
                        batch(|| {
                            if let Some(waiting) = waiting.get_untracked() {
                                waiting.called_off.set(true);
                                end_submission();
                            }
                        });
                    }),
                )
        })
    };

    let unchecked = move || {
        issue.with(|issue| match issue {
            Some(Issue::Unchecked { action, .. } | Issue::Uninspected { action, .. }) => {
                Some(*action)
            }
            _ => None,
        })
    };
    let uninspected = move || issue.with(|issue| matches!(issue, Some(Issue::Uninspected { .. })));
    let issue_choices = move || {
        let submit = Rc::clone(&issue_submit);
        when(
            move || unchecked().is_some(),
            move || {
                let (again, plain) = (Rc::clone(&submit), Rc::clone(&submit));
                ui::compose_header_row(
                    SharedString::default(),
                    view()
                        .flex_row()
                        .flex_wrap()
                        .gap_2()
                        .child(
                            ui::sized_button(Variant::Outline, ButtonSize::Sm, move || {
                                SharedString::from(if unchecked() == Some(Action::Save) {
                                    nsh_core::t!("compose.security.check_again_save")
                                } else {
                                    nsh_core::t!("compose.security.check_again")
                                })
                            })
                            .on_press(move || {
                                if let Some(action) = untracked(unchecked) {
                                    again(action);
                                }
                            }),
                        )
                        .child(
                            ui::sized_button(Variant::Outline, ButtonSize::Sm, move || {
                                SharedString::from(if uninspected() {
                                    nsh_core::t!("compose.attachment_send_uninspected")
                                } else if unchecked() == Some(Action::Save) {
                                    nsh_core::t!("compose.security.save_plain")
                                } else {
                                    nsh_core::t!("compose.security.send_plain")
                                })
                            })
                            .on_press(move || {
                                if let Some(action) = untracked(unchecked) {
                                    if untracked(uninspected) {
                                        send_uninspected.set(true);
                                    } else {
                                        accepted_plain.set(Some(action));
                                        // A later look at the keys no longer
                                        // turns encryption on.
                                        if action.sends() {
                                            protection_chosen.set(true);
                                        }
                                    }
                                    plain(action);
                                }
                            }),
                        ),
                    None,
                )
            },
        )
    };
    let visible_issue = computed(move || {
        if retired.get() {
            return Some(Issue::MailboxChanged);
        }
        issue
            .get()
            .or_else(|| choosing_sender.get().then_some(Issue::ChooseQuoteSender))
    });
    let issue_row = move |recipients: bool| {
        when(
            move || {
                visible_issue.with(|current| {
                    current
                        .as_ref()
                        .is_some_and(|issue| issue.about_recipients() == recipients)
                })
            },
            move || {
                ui::compose_header_row(
                    SharedString::default(),
                    ui::inline_error(move || {
                        visible_issue.with(|err| err.as_ref().map(Issue::text).unwrap_or_default())
                    }),
                    None,
                )
            },
        )
    };

    let quote_row = move |height: BodyHeight| {
        when(
            move || {
                quote.with(|quote| {
                    quote
                        .as_ref()
                        .is_some_and(|draft| draft.text.is_some() || draft.html.is_some())
                })
            },
            move || quote_collapsible(quote, height),
        )
    };
    let footer = move || extensions.render_slot_with(SlotId::ComposeFooter, compose_ctx);

    // The rows are made again when the window turns between cramped and roomy.
    // What they edit lives in `fields` and stays.
    let compact = computed(ui::is_cramped);
    let layout = dynamic(move || {
        let compact = compact.get();
        untracked(|| {
            if !compact {
                return vec![
                    wide_toolbar().into_element(),
                    schedule_note().into_element(),
                    waiting_band().into_element(),
                    importing_band().into_element(),
                    sender_row().into_element(),
                    recipient_rows().into_element(),
                    replies.banner(store, quote).into_element(),
                    issue_row(true).into_element(),
                    security.row(false).into_element(),
                    subject_row().into_element(),
                    meeting.row().into_element(),
                    attachment_bar().into_element(),
                    attachment_security_bar().into_element(),
                    options.notice(attached_size).into_element(),
                    issue_row(false).into_element(),
                    issue_choices().into_element(),
                    editor_area(BodyHeight::Pane),
                    quote_row(BodyHeight::Pane).into_element(),
                    footer(),
                ];
            }
            let visible = signal(px(0.0));
            let height = BodyHeight::Flow(visible);
            // One scroll view holds every row, so the keyboard never leaves
            // the text without room. Progress and problems stay over it, in
            // sight wherever it is scrolled.
            vec![
                compact_toolbar().into_element(),
                schedule_note().into_element(),
                waiting_band().into_element(),
                importing_band().into_element(),
                issue_row(true).into_element(),
                issue_row(false).into_element(),
                issue_choices().into_element(),
                scroll()
                    .flex_1()
                    .min_h(px(0.0))
                    .keyboard_taps(KeyboardTaps::Handled)
                    .on_layout(move |bounds: &Bounds<Points>| visible.set(bounds.size.height))
                    .child(
                        view()
                            .min_h(relative(1.0))
                            .child(
                                view()
                                    .flex_row()
                                    .flex_wrap()
                                    .items_center()
                                    .gap_2()
                                    .px_5()
                                    .child(
                                        extensions
                                            .render_slot_with(SlotId::ComposeToolbar, compose_ctx),
                                    ),
                            )
                            .child(sender_row())
                            .child(recipient_rows())
                            .child(replies.banner(store, quote))
                            .child(security.row(true))
                            .child(subject_row())
                            .child(meeting.row())
                            .child(attachment_bar())
                            .child(attachment_security_bar())
                            .child(options.notice(attached_size))
                            .child(editor_area(height))
                            .child(quote_row(height))
                            .child(footer()),
                    )
                    .into_element(),
            ]
        })
    });

    view()
        .flex_1()
        .min_h(px(0.0))
        .bg(ui::writing_surface)
        .child(layout)
        .child(schedule_dialog)
        .child(meeting.dialog(store, mark_dirty))
        .child(template_dialog)
        .child(merge.dialog())
        .child(catalog)
        .child(previews.modal(|_, _| false))
        .child(key_lookup::dialog(security))
}

/// A remounted composer may be restoring an old address. Refresh the menu
/// after settings changes, without silently changing who the mail is from.
fn sender_choices(store: Store, initial: Vec<ComposeSender>) -> Signal<Vec<ComposeSender>> {
    let choices = signal(initial);
    let revision = signal(0_u64);
    let watch = store.subscribe_events(move |event| {
        if matches!(
            event,
            Event::IdentitiesChanged { .. }
                | Event::AccountAdded(_)
                | Event::AccountUpdated(_)
                | Event::AccountRemoved { .. }
        ) {
            revision.update(|value| *value = value.wrapping_add(1));
        }
    });
    cleanup(move || store.unsubscribe_event(watch));
    effect(move || {
        let current = revision.get();
        spawn(async move {
            if let Ok(updated) = store.compose_senders().await
                && revision.try_get() == Some(current)
                && choices.with_untracked(|known| *known != updated)
            {
                choices.set(updated);
            }
        });
    });
    choices
}

/// Full-row clickable dropdown for choosing the sender account/identity.
fn sender_header_row(
    store: Store,
    selected: Signal<ComposeSender>,
    senders: Signal<Vec<ComposeSender>>,
    choosing: impl Fn() -> bool + Copy + 'static,
    busy: Signal<bool>,
    select: impl Fn(ComposeSender) + Copy + 'static,
) -> impl IntoElement {
    let address = move || {
        if choosing() {
            nsh_core::t!("compose.choose_sender").into()
        } else {
            selected.with(|sender| sender.address.clone())
        }
    };
    let trigger =
        ui::header_field_trigger(address, tr("compose.choose_sender"), move || !busy.get());
    // Only the rows follow the accounts: a menu made again would close under
    // the writer's press.
    let control = ui::menu(trigger, false).child(dynamic(move || {
        let choices = senders.with(|senders| {
            senders
                .iter()
                .filter(|s| store.sender_current(s))
                .cloned()
                .collect::<Vec<_>>()
        });
        let mut counts = HashMap::new();
        for choice in &choices {
            *counts
                .entry(choice.address.to_ascii_lowercase())
                .or_insert(0_usize) += 1;
        }
        choices
            .into_iter()
            .map(|sender| {
                let choice = sender.clone();
                let address = sender.address.as_str();
                let label = if counts
                    .get(&address.to_ascii_lowercase())
                    .is_some_and(|n| *n > 1)
                {
                    format!(
                        "{address} · {}",
                        store.folder_account_address(sender.account)
                    )
                } else {
                    address.to_owned()
                };
                ui::check_menu_item(
                    move || label.clone(),
                    move || !choosing() && selected.with(|current| *current == choice),
                    move || {
                        if !busy.get_untracked() {
                            select(sender.clone());
                        }
                    },
                )
                .into_element()
            })
            .collect::<Vec<_>>()
    }));

    ui::compose_header_row(tr("compose.from"), control, None)
}

/// A new pick starts over: what an earlier one could not attach is old news.
fn forget_file_problems(issue: Signal<Option<Issue>>) {
    if issue.with_untracked(|issue| matches!(issue, Some(Issue::Files(_)))) {
        issue.set(None);
    }
}

fn is_outgoing_attachment_risky(file: &AttachedFile) -> bool {
    use crate::attachment_security::{
        PolicyDecision, evaluate_action, inspect_attachment_bytes, inspect_attachment_metadata,
        inspect_staged_probe,
    };

    let att = &file.attachment;
    let described = fluxmail_proto::Attachment {
        part: fluxmail_proto::PartId(String::new()),
        name: Some(att.name.clone()),
        mime_type: att.mime_type.clone(),
        size: attachment_size(att).unwrap_or_default(),
        content_id: att.content_id.clone(),
        inline: att.content_id.is_some(),
        location: fluxmail_proto::AttachmentLocation::LocalMessage,
    };
    let report = match &att.content {
        AttachmentContent::Bytes(bytes) => inspect_attachment_bytes(&described, &bytes.0, false),
        // A large file is in the engine: judge it by the start it answered.
        _ => file
            .lease
            .as_ref()
            .and_then(StagedFile::probe)
            .and_then(|probe| inspect_staged_probe(&described, probe))
            .unwrap_or_else(|| inspect_attachment_metadata(&described)),
    };
    evaluate_action(&report, fluxmail_proto::AttachmentAction::Forward) != PolicyDecision::Allow
}
fn quote_collapsible(quote: Signal<Option<Rc<Draft>>>, height: BodyHeight) -> impl IntoElement {
    let show = signal(false);
    view()
        .px_5()
        .py_2()
        .border_t(px(1.0))
        .border_color(move || nsh_base::theme().border)
        .gap_2()
        .child(
            ui::sized_button(Variant::Ghost, ButtonSize::Xs, move || {
                if show.get() {
                    nsh_core::t!("compose.hide_quote")
                } else {
                    nsh_core::t!("compose.show_quote")
                }
            })
            .self_start()
            .on_press(move || show.update(|open| *open = !*open)),
        )
        .child(when(show, move || {
            let preview = ui::note(move || {
                quote.with(|quote| {
                    let preview = quote
                        .as_ref()
                        .and_then(|draft| draft.text.as_deref())
                        .unwrap_or_default()
                        .trim_start_matches('\n');
                    SharedString::from(Arc::<str>::from(preview))
                })
            });
            match height {
                BodyHeight::Pane => scroll().max_h(px(160.0)).child(preview).into_element(),
                BodyHeight::Flow(_) => preview.into_element(),
            }
        }))
}

fn apply_body_to_draft(draft: &mut Draft, entered_text: &str, entered_html: &str) {
    if entered_text.is_empty() && entered_html.is_empty() {
        return;
    }
    draft.text = Some(match draft.text.take() {
        Some(quote) if !quote.is_empty() => {
            let gap = if quote.starts_with("\n\n") {
                ""
            } else {
                "\n\n"
            };
            format!("{entered_text}{gap}{quote}")
        }
        _ => entered_text.to_owned(),
    });

    let body_html = if entered_html.is_empty() {
        escape_plain_html(entered_text)
    } else {
        entered_html.to_owned()
    };
    draft.html = Some(match draft.html.take() {
        Some(quote) if !quote.is_empty() => format!("<div>{body_html}</div>{quote}"),
        _ => body_html,
    });
}

#[cfg(test)]
mod tests {
    use fluxmail_proto::{
        Account, AccountId, Bytes, EmailAddress, Event, Failure, FailureKind, GmailSettings,
        Identity, IdentityId, MessageId, PartId, Query, Response, ServerSettings, Template,
        TemplateDraft, TemplateId,
    };

    use super::*;
    use crate::{
        backend::{Backend, BoxFuture, SharedBackend},
        extensions::Extensions,
    };
    use nsh_core::element::Root;

    static QUOTE_GATE: std::sync::Mutex<Option<async_channel::Receiver<()>>> =
        std::sync::Mutex::new(None);
    static TEMPLATES_FAIL: std::sync::atomic::AtomicBool =
        std::sync::atomic::AtomicBool::new(false);

    /// Lets one test change what its backend answers and announces. Each test
    /// has its own, as `cargo test` runs them side by side.
    struct Outside {
        events: std::sync::Mutex<Option<async_channel::Sender<Event>>>,
        /// Holds the identities back until the test drops the sender.
        identities: std::sync::Mutex<Option<async_channel::Receiver<()>>>,
        original_gone: std::sync::atomic::AtomicBool,
        saved: std::sync::Mutex<Option<Draft>>,
    }

    impl Outside {
        const fn new() -> Self {
            Self {
                events: std::sync::Mutex::new(None),
                identities: std::sync::Mutex::new(None),
                original_gone: std::sync::atomic::AtomicBool::new(false),
                saved: std::sync::Mutex::new(None),
            }
        }

        /// The account now opens another mailbox.
        fn move_account(&self) {
            self.events
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .try_send(Event::AccountUpdated(gmail("moved@example.org")))
                .unwrap();
        }
    }

    static OPEN_MENU: Outside = Outside::new();
    static MOVED_REPLY: Outside = Outside::new();

    fn gmail(address: &str) -> Account {
        Account {
            id: AccountId::new(1),
            display_name: "Ada".to_owned(),
            address: EmailAddress::parse(address).unwrap(),
            settings: Some(ServerSettings::Gmail(GmailSettings::default())),
            sync_interval_secs: None,
        }
    }

    struct GatedQuoteBackend {
        gate: Option<async_channel::Receiver<()>>,
        outside: Option<&'static Outside>,
        staged: std::cell::RefCell<HashMap<String, Bytes>>,
        _events_sender: async_channel::Sender<Event>,
        events_receiver: async_channel::Receiver<Event>,
    }

    impl Backend for GatedQuoteBackend {
        fn request(&self, query: Query) -> BoxFuture<Result<Response, Failure>> {
            match query {
                Query::Accounts => {
                    Box::pin(async { Ok(Response::Accounts(vec![gmail("ada@example.org")])) })
                }
                Query::Identities => {
                    let gate = self
                        .outside
                        .and_then(|outside| outside.identities.lock().unwrap().clone());
                    Box::pin(async move {
                        if let Some(gate) = gate {
                            match gate.recv().await {
                                Ok(()) | Err(_) => {}
                            }
                        }
                        let identity = |id, address: &str, signature: &str| Identity {
                            id: IdentityId::new(id),
                            account: AccountId::new(1),
                            name: "Ada".to_owned(),
                            address: EmailAddress::parse(address).unwrap(),
                            reply_to: None,
                            signature: signature.to_owned(),
                            signature_html: None,
                            is_default: id == 1,
                            remote_id: None,
                            signature_position: Default::default(),
                        };
                        Ok(Response::Identities(vec![
                            identity(1, "ada@example.org", "Ada Lovelace"),
                            identity(2, "alias@example.org", "Alias desk"),
                        ]))
                    })
                }
                Query::Mailboxes => Box::pin(async { Ok(Response::Mailboxes(Vec::new())) }),
                Query::SyncStates => Box::pin(async { Ok(Response::SyncStates(Vec::new())) }),
                Query::Outbox => Box::pin(async { Ok(Response::Outbox(Vec::new())) }),
                Query::SenderLogos => Box::pin(async { Ok(Response::SenderLogos(Vec::new())) }),
                Query::SiteIcons => Box::pin(async { Ok(Response::SiteIcons(Vec::new())) }),
                Query::Tags => Box::pin(async { Ok(Response::Tags(Vec::new())) }),
                Query::SavedSearches => Box::pin(async { Ok(Response::SavedSearches(Vec::new())) }),
                Query::ReplyReminders => {
                    Box::pin(async { Ok(Response::ReplyReminders(Vec::new())) })
                }
                Query::SenderPolicies => {
                    Box::pin(async { Ok(Response::SenderPolicies(Default::default())) })
                }
                Query::ScreenedSenders => {
                    Box::pin(async { Ok(Response::ScreenedSenders(Vec::new())) })
                }
                Query::PendingOperations => {
                    Box::pin(async { Ok(Response::PendingOperations(Vec::new())) })
                }
                Query::Attachment { .. } => {
                    let payload = if self.staged.borrow().is_empty() {
                        b"original part".to_vec()
                    } else {
                        b"replacement part".to_vec()
                    };
                    Box::pin(async move { Ok(Response::Attachment(Bytes(payload))) })
                }
                Query::ForwardedMessage { .. } => {
                    let raw = if self.staged.borrow().len() <= 1 {
                        b"original message".to_vec()
                    } else {
                        b"replacement message".to_vec()
                    };
                    Box::pin(async move { Ok(Response::ForwardedMessage(Bytes(raw))) })
                }
                Query::StageAttachment { bytes } => {
                    let mut staged = self.staged.borrow_mut();
                    let token = staged.len().to_string();
                    staged.insert(token.clone(), bytes);
                    Box::pin(async move { Ok(Response::StageAttachment(token)) })
                }
                Query::StagedAttachment { token } => {
                    let bytes = self.staged.borrow().get(&token).cloned().unwrap();
                    Box::pin(async move { Ok(Response::StagedAttachment(bytes)) })
                }
                Query::Keys => Box::pin(async { Ok(Response::Keys(Vec::new())) }),
                Query::Templates => Box::pin(async {
                    if TEMPLATES_FAIL.load(std::sync::atomic::Ordering::Relaxed) {
                        return Err(Failure::new(FailureKind::Unavailable, "offline"));
                    }
                    Ok(Response::Templates(vec![Template {
                        id: TemplateId::new(1),
                        name: "Shift notice".to_owned(),
                        draft: TemplateDraft {
                            identity: None,
                            to: Vec::new(),
                            cc: Vec::new(),
                            bcc: Vec::new(),
                            subject: "Night shift".to_owned(),
                            text: None,
                            html: None,
                            attachments: Vec::new(),
                        },
                    }]))
                }),
                Query::MessageSummary { id } => {
                    if self.outside.is_some_and(|outside| {
                        outside
                            .original_gone
                            .load(std::sync::atomic::Ordering::SeqCst)
                    }) {
                        return Box::pin(async {
                            Err(Failure::new(FailureKind::NotFound, "gone"))
                        });
                    }
                    let mut summary = crate::store::security_tests::setup_message();
                    summary.id = id;
                    Box::pin(async move { Ok(Response::MessageSummary(summary)) })
                }
                Query::QuotedDraft { request } => {
                    if self.outside.is_some() {
                        let quote = signed_quote(request.message);
                        return Box::pin(async move { Ok(quote) });
                    }
                    let gate = self.gate.clone();
                    Box::pin(async move {
                        if let Some(gate) = gate {
                            match gate.recv().await {
                                Ok(()) | Err(_) => {}
                            }
                        }
                        Ok(Response::QuotedDraft {
                            draft: new_draft(ComposeId(1), AccountId::new(1)),
                            unsigned: None,
                        })
                    })
                }
                _ => Box::pin(async { Err(Failure::new(FailureKind::Unavailable, "not in test")) }),
            }
        }

        fn send(&self, command: fluxmail_proto::Command) -> BoxFuture<Result<(), Failure>> {
            match command {
                fluxmail_proto::Command::ReleaseStagedAttachment { token } => {
                    self.staged.borrow_mut().remove(&token);
                }
                fluxmail_proto::Command::SaveDraft { draft, .. } => {
                    if let Some(outside) = self.outside {
                        *outside.saved.lock().unwrap() = Some(draft);
                    }
                }
                _ => {}
            }
            Box::pin(async { Ok(()) })
        }

        fn subscribe(&self) -> async_channel::Receiver<Event> {
            self.events_receiver.clone()
        }
    }

    fn open_gated_backend() -> BoxFuture<Result<SharedBackend, Failure>> {
        let gate = QUOTE_GATE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        open_backend(gate, None)
    }

    fn open_backend(
        gate: Option<async_channel::Receiver<()>>,
        outside: Option<&'static Outside>,
    ) -> BoxFuture<Result<SharedBackend, Failure>> {
        let (events_sender, events_receiver) = async_channel::unbounded();
        if let Some(outside) = outside {
            *outside.events.lock().unwrap() = Some(events_sender.clone());
        }
        let backend = GatedQuoteBackend {
            gate,
            outside,
            staged: std::cell::RefCell::default(),
            _events_sender: events_sender,
            events_receiver,
        };
        Box::pin(async move { Ok(Rc::new(backend) as SharedBackend) })
    }

    fn requote_snapshot() -> ComposeSnapshot {
        let account = AccountId::new(1);
        let ada = ComposeSender {
            account,
            mailbox: 0,
            identity: IdentityId::new(1),
            address: SharedString::from("ada@example.org"),
        };
        let alias = ComposeSender {
            account,
            mailbox: 0,
            identity: IdentityId::new(2),
            address: SharedString::from("alias@example.org"),
        };
        ComposeSnapshot {
            prepared: Prepared {
                senders: vec![ada.clone(), alias],
                quote: None,
                unsigned: None,
                initial_body: Some(SharedString::from("Here is the reply.")),
                initial_to: vec![Correspondent {
                    address: "grace@example.org".to_owned(),
                    name: None,
                }],
            },
            sender: ada,
            to_chips: Vec::new(),
            to_input: "grace@example.org".to_owned(),
            cc_chips: Vec::new(),
            cc_input: String::new(),
            bcc_chips: Vec::new(),
            bcc_input: String::new(),
            show_cc: false,
            show_bcc: false,
            subject: "Re: Observation request".to_owned(),
            meeting: None,
            meeting_source: None,
            editor_mode: EditorMode::RichText,
            md_preview: false,
            markdown: String::new(),
            rich_doc: RichDocSession::new(None),
            attachments: Vec::new(),
            next_attachment_id: 1,
            priority: None,
            request_receipt: false,
            protection: None,
            protection_chosen: false,
            delivery: DeliveryChoice::default(),
            schedule: None,
            sealed: false,
            dirty: Cell::new(true),
        }
    }

    #[component]
    fn RequoteProbe() -> impl IntoElement {
        compose_probe(open_gated_backend, Some(requote_snapshot()))
    }

    #[component]
    fn TemplatesProbe() -> impl IntoElement {
        compose_probe(|| open_backend(None, None), Some(requote_snapshot()))
    }

    #[component]
    fn OpenMenuProbe() -> impl IntoElement {
        compose_probe(
            || open_backend(None, Some(&OPEN_MENU)),
            Some(requote_snapshot()),
        )
    }

    /// A reply prepared from the backend's quote, as the composer opens one.
    #[component]
    fn MovedReplyProbe() -> impl IntoElement {
        compose_probe(|| open_backend(None, Some(&MOVED_REPLY)), None)
    }

    /// The reply quote a signed identity gets: a file read from the original
    /// and one that needs nothing stored.
    fn signed_quote(original: MessageId) -> Response {
        let file = |name: &str, content| NewAttachment {
            name: name.to_owned(),
            mime_type: "text/plain".to_owned(),
            content_id: None,
            content,
        };
        let part = AttachmentContent::Part {
            message: original,
            part: PartId("2".to_owned()),
        };
        Response::QuotedDraft {
            draft: Draft {
                identity: Some(IdentityId::new(1)),
                expected_sender: Some("ada@example.org".to_owned()),
                to: vec![Correspondent {
                    name: None,
                    address: "grace@example.org".to_owned(),
                }],
                text: Some("\n\n-- \nAda Lovelace\n\n> The roof is open.".to_owned()),
                html: Some(
                    "<p><br></p><div>-- <br>Ada Lovelace</div>\
                     <blockquote type=\"cite\">The roof is open.</blockquote>"
                        .to_owned(),
                ),
                attachments: vec![
                    file("original.txt", part),
                    file("own.txt", AttachmentContent::Bytes(Bytes(vec![1, 2, 3]))),
                ],
                reply_of: Some(original),
                ..new_draft(ComposeId(1), AccountId::new(1))
            },
            unsigned: Some(QuotedBody {
                text: "\n\n> The roof is open.".to_owned(),
                html: "<p><br></p><blockquote type=\"cite\">The roof is open.</blockquote>"
                    .to_owned(),
            }),
        }
    }

    fn compose_probe(
        open: fn() -> BoxFuture<Result<SharedBackend, Failure>>,
        snapshot: Option<ComposeSnapshot>,
    ) -> impl IntoElement {
        let store = Store::start(open);
        provide_context(store);
        provide_context(Extensions::new());
        let cache = ComposeTabCache::new(None, false);
        cache.open(1);
        if let Some(snapshot) = snapshot {
            cache.save(1, Rc::new(snapshot));
        }
        let shown = signal(true);
        view()
            .child(when(
                // As in the workbench, mount a restored editor only after
                // its account snapshot is available to the From menu.
                move || shown.get() && matches!(store.load(), crate::store::Load::Ready),
                move || {
                    let session = ComposeSession::start(
                        store,
                        ComposeId(1),
                        ComposeRequest::Reply(
                            MessageId::new(31),
                            Some(SharedString::from("Here is the reply.")),
                        ),
                        None,
                        Some(cache),
                    );
                    compose_surface(store, session, || {})
                },
            ))
            .child(
                nsh_base::button()
                    .child(text("Switch tab"))
                    .on_press(move || shown.set(false)),
            )
            .child(
                nsh_base::button()
                    .child(text("Back"))
                    .on_press(move || shown.set(true)),
            )
    }

    #[test]
    fn switching_tabs_during_a_sender_requote_leaves_the_editor_editable_and_sendable() {
        let dir = tempfile::tempdir().unwrap();
        let (gate_sender, gate_receiver) = async_channel::bounded(1);
        *QUOTE_GATE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(gate_receiver);
        let mut config =
            nsh_engine::EngineConfig::new(crate::configure_root(Root::of::<RequoteProbe>()));
        config.data_dir = Some(dir.path().to_owned());
        let mut app = nsh_testing::Headless::start(config).unwrap();
        app.wait_for("label:Choose sending account").unwrap();
        app.press("label:Choose sending account").unwrap();
        app.wait_for("role:menuitemradio[alias@example.org]")
            .unwrap();
        app.press("role:menuitemradio[alias@example.org]").unwrap();
        assert!(
            !app.screen().enabled("role:button[Send]").unwrap(),
            "Send must wait while the sender requote is running"
        );

        app.press("role:button[Switch tab]").unwrap();
        app.press("role:button[Back]").unwrap();
        app.wait_for("role:button[Send]").unwrap();
        assert!(
            app.screen().enabled("role:button[Send]").unwrap(),
            "Send must be enabled after returning to a cancelled requote"
        );
        app.type_text("label:Message", " Edited").unwrap();
        drop(gate_sender);
    }

    const CHOOSE: &str = "label:Choose sending account";
    const ADA: &str = "role:menuitemradio[ada@example.org]";
    const MOVED: &str = "text:/The sending mailbox changed/";

    #[test]
    fn the_from_menu_stays_open_while_the_senders_are_read_again() {
        let dir = tempfile::tempdir().unwrap();
        let mut config =
            nsh_engine::EngineConfig::new(crate::configure_root(Root::of::<OpenMenuProbe>()));
        config.data_dir = Some(dir.path().to_owned());
        let mut app = nsh_testing::Headless::start(config).unwrap();
        app.wait_for(CHOOSE).unwrap();
        let (answer, gate) = async_channel::bounded::<()>(1);
        *OPEN_MENU.identities.lock().unwrap() = Some(gate);
        OPEN_MENU.move_account();
        app.wait_for(MOVED).unwrap();
        app.press(CHOOSE).unwrap();
        drop(answer);
        app.wait_for(ADA).unwrap();
    }

    #[test]
    fn a_reply_whose_original_left_with_its_mailbox_can_still_be_moved_and_saved() {
        const ALIAS: &str = "role:menuitemradio[alias@example.org]";
        const PLAIN: &str = "role:button[Save without encryption]";
        let dir = tempfile::tempdir().unwrap();
        let mut config =
            nsh_engine::EngineConfig::new(crate::configure_root(Root::of::<MovedReplyProbe>()));
        config.data_dir = Some(dir.path().to_owned());
        let mut app = nsh_testing::Headless::start(config).unwrap();
        app.wait_for("text:/original\\.txt/").unwrap();
        MOVED_REPLY
            .original_gone
            .store(true, std::sync::atomic::Ordering::SeqCst);
        MOVED_REPLY.move_account();
        app.wait_for(MOVED).unwrap();
        app.answer_dialogs_myself();
        app.press(CHOOSE).unwrap();
        app.wait_for(ADA).unwrap();
        app.press(ADA).unwrap();
        app.wait_until("review the mailbox", Duration::from_secs(5), |screen| {
            !screen.dialogs().is_empty()
        })
        .unwrap();
        let detail = app.pending_dialog().unwrap().message.clone().unwrap();
        assert!(detail.contains("sent as a new message"), "{detail}");
        assert!(detail.contains("original.txt"), "{detail}");
        assert!(detail.contains("attachments (1)"), "{detail}");
        app.answer_dialog(nsh_testing::DialogAnswer::Press(
            "Use this mailbox".to_owned(),
        ))
        .unwrap();
        app.wait_for_gone(MOVED, Duration::from_secs(5)).unwrap();

        // The quote may hold what was encrypted, also for the next editor.
        app.press("role:button[Switch tab]").unwrap();
        app.press("role:button[Back]").unwrap();
        app.wait_for("role:button[More message actions]").unwrap();
        let save = |app: &mut nsh_testing::Headless| {
            app.press("role:button[More message actions]").unwrap();
            app.press("role:menuitem[Save draft]").unwrap();
            app.wait_for("text:/would be stored unencrypted/").unwrap();
            assert!(MOVED_REPLY.saved.lock().unwrap().is_none());
            app.press(PLAIN).unwrap();
            app.wait_until("save the draft", Duration::from_secs(5), |_| {
                MOVED_REPLY.saved.lock().unwrap().is_some()
            })
            .unwrap();
            MOVED_REPLY.saved.lock().unwrap().take().unwrap()
        };

        // The same identity keeps its signature where it was put.
        let saved = save(&mut app);
        assert_eq!((saved.reply_of, saved.forward_of), (None, None));
        assert_eq!(saved.identity, Some(IdentityId::new(1)));
        let names: Vec<_> = saved.attachments.iter().map(|file| &file.name).collect();
        assert_eq!(names, ["own.txt"]);
        let text = saved.text.unwrap();
        let signature = text.find("Ada Lovelace").unwrap();
        assert!(
            signature < text.find("The roof is open.").unwrap(),
            "{text}"
        );

        app.press(CHOOSE).unwrap();
        app.wait_for(ALIAS).unwrap();
        app.press(ALIAS).unwrap();
        let saved = save(&mut app);
        assert_eq!((saved.reply_of, saved.forward_of), (None, None));
        assert_eq!(saved.identity, Some(IdentityId::new(2)));
        assert_eq!(saved.expected_sender.as_deref(), Some("alias@example.org"));
        // The engine signs for the new identity; the old signature is gone.
        for body in [saved.text.unwrap(), saved.html.unwrap()] {
            assert!(body.contains("The roof is open."), "{body}");
            assert!(!body.contains("Ada Lovelace"), "{body}");
        }
    }

    #[test]
    fn trying_again_loads_the_templates_after_a_failure() {
        use std::sync::atomic::Ordering;

        let dir = tempfile::tempdir().unwrap();
        let mut config = nsh_engine::EngineConfig {
            viewport: nsh_core::Size::new(px(390.0), px(844.0)),
            ..nsh_engine::EngineConfig::new(crate::configure_root(Root::of::<TemplatesProbe>()))
        };
        config.data_dir = Some(dir.path().to_owned());
        config.environment.os = nsh_core::platform::Os::Android;
        config.environment.idiom = nsh_core::platform::Idiom::Phone;
        let mut app = nsh_testing::Headless::start(config).unwrap();
        let more = "role:button[More message actions]";
        let again = "role:button[Try again]";
        let template = "label:Shift notice, Night shift";
        app.wait_for(more).unwrap();
        for task in ["role:menuitem[Templates…]", "role:menuitem[Mail merge…]"] {
            TEMPLATES_FAIL.store(true, Ordering::Relaxed);
            app.press(more).unwrap();
            app.press(task).unwrap();
            app.wait_for(again).unwrap();
            TEMPLATES_FAIL.store(false, Ordering::Relaxed);
            app.press(again).unwrap();
            app.wait_for(template).unwrap();
            app.press("label:Close").unwrap();
            app.wait_for_gone(template, Duration::from_secs(5)).unwrap();
        }
    }

    fn imported_file() -> NewAttachment {
        NewAttachment {
            name: "notes.txt".to_owned(),
            mime_type: String::new(),
            content_id: None,
            content: AttachmentContent::Bytes(Bytes(vec![1, 2, 3])),
        }
    }

    #[component]
    fn ForwardSnapshotProbe() -> impl IntoElement {
        let store = Store::start(|| open_backend(None, None));
        let extensions = Extensions::new();
        let finished = signal(false);
        effect(move || {
            if !matches!(store.load(), crate::store::Load::Ready) {
                return;
            }
            spawn(async move {
                let message = MessageId::new(31);
                let part = PartId("2".to_owned());
                let mut editor = new_draft(ComposeId(1), AccountId::new(1));
                editor.attachments = vec![
                    NewAttachment {
                        content: AttachmentContent::Part {
                            message,
                            part: part.clone(),
                        },
                        ..imported_file()
                    },
                    NewAttachment {
                        content: AttachmentContent::Message(message),
                        ..imported_file()
                    },
                ];
                let mut submitted = editor.clone();
                let mut leases = Vec::new();
                assert_eq!(
                    files::check_outgoing(
                        &mut submitted.attachments,
                        store,
                        Some(extensions),
                        &mut leases,
                        &Cell::new(false),
                    )
                    .await,
                    Ok(Outgoing::Clear)
                );
                // Both sources now resolve to different bytes. The draft sent
                // to the engine must still resolve to exactly what was checked.
                let replacement = store
                    .query_raw(Query::Attachment {
                        message,
                        part,
                        range: None,
                    })
                    .await
                    .unwrap();
                assert!(
                    matches!(replacement, Response::Attachment(bytes) if bytes.0 == b"replacement part")
                );
                let replacement = store
                    .query_raw(Query::ForwardedMessage { id: message })
                    .await
                    .unwrap();
                assert!(
                    matches!(replacement, Response::ForwardedMessage(value) if value.0 == b"replacement message")
                );
                for (attachment, (original, a_part)) in submitted.attachments.iter().zip([
                    (b"original part".as_slice(), true),
                    (b"original message".as_slice(), false),
                ]) {
                    // The engine takes a whole message's blind recipients
                    // out, and has to know one for that.
                    let token = match &attachment.content {
                        AttachmentContent::Staged {
                            token,
                            source: None,
                            copied_from: Some((from, copied)),
                            ..
                        } if *from == message && copied.is_some() == a_part => Some(token.clone()),
                        _ => None,
                    }
                    .unwrap();
                    let reply = store
                        .query_raw(Query::StagedAttachment { token })
                        .await
                        .unwrap();
                    assert!(
                        matches!(reply, Response::StagedAttachment(bytes) if bytes.0 == original)
                    );
                }
                drop(leases);
                assert!(matches!(
                    editor.attachments.as_slice(),
                    [
                        NewAttachment {
                            content: AttachmentContent::Part { .. },
                            ..
                        },
                        NewAttachment {
                            content: AttachmentContent::Message(_),
                            ..
                        },
                    ]
                ));
                finished.set(true);
            });
        });
        when(finished, || text("Forward snapshots retained"))
    }

    #[test]
    fn forwarding_submits_the_inspected_part_and_message_not_the_updated_sources() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = nsh_engine::EngineConfig::new(crate::configure_root(Root::of::<
            ForwardSnapshotProbe,
        >()));
        config.data_dir = Some(dir.path().to_owned());
        let mut app = nsh_testing::Headless::start(config).unwrap();
        app.wait_for("Forward snapshots retained").unwrap();
    }

    #[test]
    fn forwarded_files_can_be_removed_but_quoted_images_stay() {
        let mut file = AttachedFile {
            id: 1,
            origin: AttachmentOrigin::Forward,
            lease: None,
            source_address: None,
            attachment: NewAttachment {
                content: AttachmentContent::Part {
                    message: MessageId::new(31),
                    part: PartId("2".to_owned()),
                },
                ..imported_file()
            },
        };
        assert!(file.removable());
        assert_eq!(attachment_size(&file.attachment), None);
        file.attachment.content_id = Some("image".to_owned());
        assert!(!file.removable());
        file.origin = AttachmentOrigin::Reply;
        assert!(!file.removable());
        file.attachment.content_id = None;
        assert!(!file.removable());
        file.attachment.content = AttachmentContent::Bytes(Bytes(Vec::new()));
        assert_eq!(attachment_size(&file.attachment), Some(0));
    }

    #[component]
    fn CacheEvictionProbe() -> impl IntoElement {
        let cache = ComposeTabCache::new(None, false);
        cache.open(7);
        let kept = cache.owner_of(7);
        assert!(kept.is_live());
        assert!(cache.begin(7, Action::Send));
        assert!(!cache.begin(7, Action::Send));
        cache.store_issue(7, Issue::AttachmentBlocked);
        cache.push_import(7, Ok((imported_file(), None)));
        cache.retain(|_| false);
        assert!(!cache.is_active(7));
        assert!(cache.state_of(7).is_none());
        assert!(!kept.is_live(), "retain must dispose the session owner");
        assert!(cache.take_imports(7).is_empty());
        // An import that finishes after its session closed is dropped too.
        cache.push_import(7, Ok((imported_file(), None)));
        assert!(cache.take_imports(7).is_empty());
        // Removing one closed session disposes only its own owner.
        cache.open(8);
        let removed = cache.owner_of(8);
        cache.remove(8);
        assert!(!removed.is_live(), "remove must dispose the session owner");
        text("cache eviction ok")
    }

    #[test]
    fn closing_a_compose_session_evicts_its_cached_state_and_drops_late_imports() {
        let dir = tempfile::tempdir().unwrap();
        let mut config =
            nsh_engine::EngineConfig::new(crate::configure_root(nsh_core::element::Root::of::<
                CacheEvictionProbe,
            >()));
        config.data_dir = Some(dir.path().to_owned());
        let mut app = nsh_testing::Headless::start(config).unwrap();
        app.wait_for("cache eviction ok").unwrap();
    }

    #[test]
    fn initial_recipients_reject_the_entire_request_if_one_mailbox_is_invalid() {
        let named = Correspondent {
            name: Some("Ada Lovelace".to_owned()),
            address: " Ada+work@EXAMPLE.ORG ".to_owned(),
        };
        assert_eq!(
            validate_initial_to(vec![named.clone()]),
            Ok(vec![Correspondent {
                address: "Ada+work@example.org".to_owned(),
                ..named.clone()
            }])
        );
        assert_eq!(
            validate_initial_to(vec![
                named,
                Correspondent {
                    name: None,
                    address: "bad..address@example.org".to_owned(),
                }
            ]),
            Err(Issue::InvalidAddress("compose.to"))
        );
    }

    #[test]
    fn parses_plain_and_named_recipients() {
        let original = [Correspondent {
            name: Some("Doe, Ada".to_owned()),
            address: "ada@example.com".to_owned(),
        }];
        let parsed = parse_recipient_tokens(
            "ada@EXAMPLE.COM； Grace Hopper <grace@example.org>\n",
            &original,
            "compose.to",
        );
        assert_eq!(
            parsed,
            Ok(vec![
                original[0].clone(),
                Correspondent {
                    name: Some("Grace Hopper".to_owned()),
                    address: "grace@example.org".to_owned(),
                },
            ])
        );
        assert!(matches!(
            parse_recipient_tokens("a..b@example.org", &[], "compose.bcc"),
            Err(Issue::InvalidAddress("compose.bcc"))
        ));
    }

    #[test]
    fn rich_html_prepends_above_quoted_html_preserving_inline_attachments() {
        let mut draft = new_draft(ComposeId(1), AccountId::new(1));
        draft.text = Some("\n\n> Original text".to_owned());
        draft.html = Some("<blockquote><img src=\"cid:original\"></blockquote>".to_owned());
        let original = MessageId::new(31);
        draft.reply_of = Some(original);
        draft.attachments.push(NewAttachment {
            name: "picture.png".to_owned(),
            mime_type: "image/png".to_owned(),
            content_id: Some("original".to_owned()),
            content: AttachmentContent::Part {
                message: original,
                part: PartId("2".to_owned()),
            },
        });
        let files = draft.attachments.clone();
        apply_body_to_draft(
            &mut draft,
            "Hello bold",
            "<p>Hello <strong>bold</strong></p>",
        );
        assert_eq!(draft.text.as_deref(), Some("Hello bold\n\n> Original text"));
        assert_eq!(
            draft.html.as_deref(),
            Some(
                "<div><p>Hello <strong>bold</strong></p></div><blockquote><img src=\"cid:original\"></blockquote>"
            )
        );
        assert_eq!(draft.attachments, files);
        assert_eq!(draft.reply_of, Some(original));
    }
}
