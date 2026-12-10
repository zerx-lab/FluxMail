//! Independent compose tab (desktop) and modal (compact) supporting rich text,
//! Markdown with live split preview, file attachments, full-row sender picker,
//! and recipient chips with contact memory & live autocomplete.

use std::{collections::HashMap, path::PathBuf, rc::Rc, sync::Arc};

use fluxmail_proto::{
    AccountId, AttachmentContent, Bytes, ComposeId, Correspondent, Draft, EmailAddress,
    NewAttachment, Priority, QuoteKind, QuoteLabels, QuoteRequest, QuoteStyle,
};
use nsh_core::{
    element::{blocking, pick_paths},
    file_dialog::OpenDialog,
    keymap::When,
    prelude::*,
};

use crate::{
    extensions::{ComposeContext, SlotId, SurfaceId, ensure_extensions},
    i18n::tr,
    mail_security::format_file_size,
    nav::{ComposeRequest, ensure_nav},
    store::{ComposeSender, ContactSuggestion, Message, Store, next_compose_id, use_store},
    ui::{
        self, ButtonSize, FilterTab, Icon, ModalPlacement, RichDocSession, Variant,
        escape_plain_html, markdown_to_html_and_text,
    },
};

const MOBILE_DIALOG_WIDTH: Points = px(560.0);
const MAX_ATTACHMENT_BYTES: usize = 25 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum EditorMode {
    #[default]
    RichText,
    Markdown,
}
/// An attachment added by the user from disk or inherited from a forwarded message.
#[derive(Clone, PartialEq)]
struct AttachedFile {
    id: u64,
    name: SharedString,
    size: u64,
    removable: bool,
    attachment: NewAttachment,
}

#[derive(Clone, PartialEq)]
struct Prepared {
    senders: Vec<ComposeSender>,
    quote: Option<Rc<Draft>>,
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
    editor_mode: EditorMode,
    md_preview: bool,
    markdown: String,
    rich_doc: RichDocSession,
    attachments: Vec<AttachedFile>,
    next_attachment_id: u64,
    priority: Option<Priority>,
    request_receipt: bool,
    dirty: bool,
}

/// Persistent pure-data cache for open compose tabs so switching tabs preserves
/// all work without holding disposed signals.
#[derive(Clone, Copy)]
pub(crate) struct ComposeTabCache {
    snapshots: Stored<HashMap<u64, ComposeSnapshot>>,
}

impl ComposeTabCache {
    pub(crate) fn new() -> Self {
        Self {
            snapshots: stored(HashMap::new()),
        }
    }

    fn get(&self, id: u64) -> Option<ComposeSnapshot> {
        self.snapshots.with(|map| map.get(&id).cloned())
    }

    fn save(&self, id: u64, snapshot: ComposeSnapshot) {
        self.snapshots.with(|map| {
            map.insert(id, snapshot);
        });
    }

    fn remove(&self, id: u64) {
        self.snapshots.with(|map| {
            map.remove(&id);
        });
    }
}

#[derive(Clone)]
struct ComposeSession {
    compose: ComposeId,
    prepared: Signal<Option<Result<Prepared, Message>>>,
    restored: Stored<Option<ComposeSnapshot>>,
    active_fields: Stored<Option<ComposeFields>>,
    revision: Signal<u32>,
    busy: Signal<bool>,
    dirty: Signal<bool>,
    title: Signal<Option<SharedString>>,
    pending: Signal<Option<Action>>,
    issue: Signal<Option<Issue>>,
    saved_notice: Signal<bool>,
    editor_mode: Signal<EditorMode>,
    md_preview: Signal<bool>,
    selection_rev: Signal<u64>,
    request: ComposeRequest,
}

impl ComposeSession {
    fn start(
        store: Store,
        compose: ComposeId,
        request: ComposeRequest,
        snapshot: Option<ComposeSnapshot>,
    ) -> Self {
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
                        snap.dirty,
                        title,
                    )
                }
                None => (None, EditorMode::RichText, true, false, None),
            };
        let needs_load = snapshot.is_none();
        let session = Self {
            compose,
            prepared: signal(prepared_init),
            restored: stored(snapshot),
            active_fields: stored(None),
            revision: signal(0),
            busy: signal(false),
            dirty: signal(dirty_init),
            title: signal(title_init),
            pending: signal(None),
            issue: signal(None),
            saved_notice: signal(false),
            editor_mode: signal(editor_mode_init),
            md_preview: signal(md_preview_init),
            selection_rev: signal(0),
            request,
        };
        if needs_load {
            session.load(store);
        }
        session
    }

    fn load(&self, store: Store) {
        let req = self.request.clone();
        let compose = self.compose;
        let prepared = self.prepared;
        let title = self.title;
        prepared.set(None);
        store.run_operation(async move {
            let result = prepare_request(req, store, compose).await;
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
                Err(error) => {
                    store.report("compose.load_failed", error.clone());
                }
            }
            prepared.try_set(Some(result));
        });
    }

    fn capture_snapshot(&self) -> Option<ComposeSnapshot> {
        untracked(|| {
            let prepared = match self.prepared.try_get().flatten() {
                Some(Ok(data)) => data,
                _ => return None,
            };
            let fields = self.active_fields.try_with(|slot| slot.clone()).flatten()?;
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
                editor_mode: self.editor_mode.try_get()?,
                md_preview: self.md_preview.try_get()?,
                markdown: fields.markdown.try_get()?,
                rich_doc: fields.rich_doc.clone(),
                attachments: fields.attachments.try_get()?,
                next_attachment_id: fields.next_attachment_id.try_with(|n| *n).unwrap_or(1),
                priority: fields.priority.try_get()?,
                request_receipt: fields.request_receipt.try_get()?,
                dirty: self.dirty.try_get().unwrap_or(false),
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
    let snapshot = cache.get(id);
    let session = ComposeSession::start(store, ComposeId(id), meta.request, snapshot);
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
    let session_for_cleanup = session.clone();
    cleanup(move || {
        if untracked(|| nav.compose_meta(id)).is_some()
            && let Some(snap) = session_for_cleanup.capture_snapshot()
        {
            cache.save(id, snap);
        }
    });
    let on_sent = move || {
        cache.remove(id);
        nav.force_close_compose(id);
    };
    compose_surface(store, session, on_sent).into_element()
}

/// Standalone composer surface (for custom layouts or isolated previews).
pub(crate) fn compose_standalone(
    request: ComposeRequest,
    on_sent: impl Fn() + Copy + 'static,
) -> impl IntoElement {
    let store = use_store();
    let id = next_compose_id();
    let session = ComposeSession::start(store, id, request, None);
    compose_surface(store, session, on_sent)
}

/// The composer off the desktops, which closes itself once the message is
/// sent: a phone gives it the whole screen, a wider window a dialog.
pub(crate) fn mobile_compose_dialog(request: Signal<Option<ComposeRequest>>) -> impl IntoElement {
    let store = use_store();
    dynamic(move || {
        request.get().map(|shown| {
            untracked(|| {
                let id = next_compose_id();
                let session = ComposeSession::start(store, id, shown.clone(), None);
                let dirty = session.dirty;
                let busy = session.busy;
                let dismiss = move || request.set(None);
                let close = move || {
                    if busy.get_untracked() {
                        return;
                    }
                    if !dirty.get_untracked() {
                        dismiss();
                        return;
                    }
                    spawn(async move {
                        if let Ok(true) = ui::confirm_destructive(
                            nsh_core::t!("compose.discard_title"),
                            "compose.discard_hint",
                            "compose.discard",
                        )
                        .await
                        {
                            dismiss();
                        }
                    });
                };
                let title = tr(shown.fallback_title_key());
                let body = view()
                    .child(ui::dialog_header(title, close))
                    .child(compose_surface(store, session, dismiss));
                let (placement, body) = if horizontal_size_class() == SizeClass::Compact {
                    (ModalPlacement::Fill, body.flex_1().min_h(px(0.0)))
                } else {
                    (
                        ModalPlacement::Center,
                        body.max_h(move || px((window().height.0 - 80.0).max(320.0))),
                    )
                };
                ui::modal(title, MOBILE_DIALOG_WIDTH, placement, close, body)
            })
        })
    })
}

async fn prepare_request(
    request: ComposeRequest,
    store: Store,
    compose: ComposeId,
) -> Result<Prepared, Message> {
    let (message, kind, initial_body) = match request {
        ComposeRequest::New => {
            return Ok(Prepared {
                senders: store.compose_senders().await?,
                quote: None,
                initial_body: None,
                initial_to: Vec::new(),
            });
        }
        ComposeRequest::NewTo(address) => {
            let initial_to =
                parse_recipient_tokens(&address, &[], "compose.to").unwrap_or_default();
            return Ok(Prepared {
                senders: store.compose_senders().await?,
                quote: None,
                initial_body: None,
                initial_to,
            });
        }
        ComposeRequest::Reply(message, body) => (message, QuoteKind::Reply, body),
        ComposeRequest::Forward(message) => (message, QuoteKind::ForwardInline, None),
    };
    let (quote, sender) = store
        .prepare_quote(QuoteRequest {
            message,
            kind,
            compose,
            identity: None,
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
                utc_offset_minutes: 0,
            },
        })
        .await?;
    let mut senders = store.compose_senders().await.unwrap_or_default();
    if !senders.iter().any(|s| s.identity == sender.identity) {
        senders.insert(0, sender.clone());
    } else if let Some(pos) = senders.iter().position(|s| s.identity == sender.identity) {
        let chosen = senders.remove(pos);
        senders.insert(0, chosen);
    }
    Ok(Prepared {
        senders,
        quote: Some(Rc::new(quote)),
        initial_body,
        initial_to: Vec::new(),
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    Save,
    Send,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Issue {
    NoRecipient,
    InvalidAddress(&'static str),
    AttachmentTooLarge(SharedString),
    AttachmentReadFailed(SharedString),
    AttachmentBlocked,
}

impl Issue {
    fn text(&self) -> SharedString {
        match self {
            Self::NoRecipient => nsh_core::t!("compose.recipient_required"),
            Self::InvalidAddress(field) => {
                nsh_core::t!("compose.recipient_invalid", field = nsh_core::t!(*field))
            }
            Self::AttachmentTooLarge(name) => {
                nsh_core::t!("compose.attachment_too_large", name = name)
            }
            Self::AttachmentReadFailed(name) => {
                nsh_core::t!("compose.attachment_read_failed", name = name)
            }
            Self::AttachmentBlocked => nsh_core::t!("compose.attachment_send_blocked"),
        }
        .into()
    }

    /// Whether it is about who the message goes to (and so shows under the
    /// recipient rows) rather than about what is attached.
    fn about_recipients(&self) -> bool {
        matches!(self, Self::NoRecipient | Self::InvalidAddress(_))
    }
}

#[derive(Clone)]
struct ComposeFields {
    sender: Signal<ComposeSender>,
    to_chips: Signal<Vec<Correspondent>>,
    to_input: Signal<String>,
    cc_chips: Signal<Vec<Correspondent>>,
    cc_input: Signal<String>,
    bcc_chips: Signal<Vec<Correspondent>>,
    bcc_input: Signal<String>,
    show_cc: Signal<bool>,
    show_bcc: Signal<bool>,
    subject: Signal<String>,
    rich_doc: RichDocSession,
    markdown: Signal<String>,
    attachments: Signal<Vec<AttachedFile>>,
    next_attachment_id: Stored<u64>,
    priority: Signal<Option<Priority>>,
    request_receipt: Signal<bool>,
}

impl PartialEq for ComposeFields {
    fn eq(&self, other: &Self) -> bool {
        self.rich_doc == other.rich_doc
    }
}

impl ComposeFields {
    fn new(
        sender: ComposeSender,
        quote: Option<&Draft>,
        initial_body: Option<&SharedString>,
        initial_to: &[Correspondent],
    ) -> Self {
        let to_list = quote
            .map(|draft| draft.to.clone())
            .filter(|list| !list.is_empty())
            .unwrap_or_else(|| initial_to.to_vec());
        let cc_list = quote.map(|draft| draft.cc.clone()).unwrap_or_default();
        let bcc_list = quote.map(|draft| draft.bcc.clone()).unwrap_or_default();
        let show_cc = !cc_list.is_empty();
        let show_bcc = !bcc_list.is_empty();
        let initial_text = initial_body.map(SharedString::as_str);
        let rich_doc = RichDocSession::new(initial_text);
        let md_text = initial_text.unwrap_or_default().to_owned();
        let mut next_id = 1_u64;
        let attachments = quote
            .map(|draft| {
                draft
                    .attachments
                    .iter()
                    .map(|att| {
                        let id = next_id;
                        next_id = next_id.wrapping_add(1);
                        let size = match &att.content {
                            AttachmentContent::Bytes(bytes) => {
                                u64::try_from(bytes.0.len()).unwrap_or(u64::MAX)
                            }
                            AttachmentContent::Part { .. } | AttachmentContent::Message(_) => 0,
                        };
                        AttachedFile {
                            id,
                            name: SharedString::from(att.name.clone()),
                            size,
                            removable: false,
                            attachment: att.clone(),
                        }
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();

        Self {
            sender: signal(sender),
            to_chips: signal(to_list),
            to_input: signal(String::new()),
            cc_chips: signal(cc_list),
            cc_input: signal(String::new()),
            bcc_chips: signal(bcc_list),
            bcc_input: signal(String::new()),
            show_cc: signal(show_cc),
            show_bcc: signal(show_bcc),
            subject: signal(quote.map(|draft| draft.subject.clone()).unwrap_or_default()),
            rich_doc,
            markdown: signal(md_text),
            attachments: signal(attachments),
            next_attachment_id: stored(next_id),
            priority: signal(None),
            request_receipt: signal(false),
        }
    }

    fn from_snapshot(snap: &ComposeSnapshot) -> Self {
        Self {
            sender: signal(snap.sender.clone()),
            to_chips: signal(snap.to_chips.clone()),
            to_input: signal(snap.to_input.clone()),
            cc_chips: signal(snap.cc_chips.clone()),
            cc_input: signal(snap.cc_input.clone()),
            bcc_chips: signal(snap.bcc_chips.clone()),
            bcc_input: signal(snap.bcc_input.clone()),
            show_cc: signal(snap.show_cc),
            show_bcc: signal(snap.show_bcc),
            subject: signal(snap.subject.clone()),
            rich_doc: snap.rich_doc.clone(),
            markdown: signal(snap.markdown.clone()),
            attachments: signal(snap.attachments.clone()),
            next_attachment_id: stored(snap.next_attachment_id),
            priority: signal(snap.priority),
            request_receipt: signal(snap.request_receipt),
        }
    }
    fn build_draft(
        &self,
        compose: ComposeId,
        quote: Option<&Draft>,
        mode: EditorMode,
        action: Action,
    ) -> Result<Draft, Issue> {
        let to = collect_field_recipients(
            self.to_chips,
            self.to_input,
            quote.map_or(&[], |d| d.to.as_slice()),
            "compose.to",
        )?;
        let cc = collect_field_recipients(
            self.cc_chips,
            self.cc_input,
            quote.map_or(&[], |d| d.cc.as_slice()),
            "compose.cc",
        )?;
        let bcc = collect_field_recipients(
            self.bcc_chips,
            self.bcc_input,
            quote.map_or(&[], |d| d.bcc.as_slice()),
            "compose.bcc",
        )?;

        if action == Action::Send && to.is_empty() && cc.is_empty() && bcc.is_empty() {
            return Err(Issue::NoRecipient);
        }

        let sender = self.sender.get_untracked();
        let mut draft = quote
            .cloned()
            .unwrap_or_else(|| new_draft(compose, sender.account));
        draft.account = sender.account;
        draft.identity = Some(sender.identity);
        draft.to = to;
        draft.cc = cc;
        draft.bcc = bcc;
        draft.subject = self.subject.get_untracked();
        draft.priority = self.priority.get_untracked();
        draft.request_receipt = self.request_receipt.get_untracked();
        draft.attachments = self
            .attachments
            .with_untracked(|files| files.iter().map(|f| f.attachment.clone()).collect());

        let (entered_html, entered_text) = match mode {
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
        };

        apply_body_to_draft(&mut draft, &entered_text, &entered_html);
        Ok(draft)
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
                        .bg(move || nsh_base::theme().background)
                        .items_center()
                        .justify_center()
                        .child(ui::loading_state("compose.loading"))
                        .into_element(),
                    Some(Err(_)) => {
                        let retry_session = session.clone();
                        view()
                            .flex_1()
                            .bg(move || nsh_base::theme().background)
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
                                Some(ComposeFields::from_snapshot(&snap))
                            } else {
                                prepared.senders.first().map(|default_sender| {
                                    ComposeFields::new(
                                        default_sender.clone(),
                                        prepared.quote.as_deref(),
                                        prepared.initial_body.as_ref(),
                                        &prepared.initial_to,
                                    )
                                })
                            };
                            match created {
                                Some(fields) => {
                                    s.active_fields.with(|slot| *slot = Some(fields.clone()));
                                    compose_editor_body(store, s, prepared, fields, on_sent)
                                        .into_element()
                                }
                                None => view()
                                    .flex_1()
                                    .bg(move || nsh_base::theme().background)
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
    let dirty = session.dirty;
    let pending = session.pending;
    let issue = session.issue;
    let saved_notice = session.saved_notice;
    let editor_mode = session.editor_mode;
    let md_preview = session.md_preview;
    let selection_rev = session.selection_rev;
    let tab_title = session.title;
    let compose = session.compose;
    let quote = prepared.quote.clone();

    let mark_dirty = move || {
        dirty.set(true);
        saved_notice.set(false);
        issue.set(None);
    };

    let fields_for_submit = fields.clone();
    let quote_for_submit = quote.clone();
    let submit = move |action: Action| {
        if busy.get_untracked() {
            return;
        }
        let mode = editor_mode.get_untracked();
        let draft =
            match fields_for_submit.build_draft(compose, quote_for_submit.as_deref(), mode, action)
            {
                Ok(draft) => draft,
                Err(err) => {
                    issue.set(Some(err));
                    return;
                }
            };
        batch(|| {
            issue.set(None);
            saved_notice.set(false);
            busy.set(true);
            pending.set(Some(action));
        });
        let extensions_for_send = extensions;
        store.run_operation(async move {
            if action == Action::Send
                && check_outgoing_attachments_blocked(&draft, extensions_for_send).await
            {
                batch(|| {
                    pending.try_set(None);
                    busy.try_set(false);
                    issue.try_set(Some(Issue::AttachmentBlocked));
                });
                return;
            }
            let result = store.queue_composition(draft, action == Action::Send).await;
            batch(|| {
                pending.try_set(None);
                busy.try_set(false);
                match result {
                    Ok(()) => match action {
                        Action::Send => {
                            dirty.try_set(false);
                            on_sent();
                        }
                        Action::Save => {
                            dirty.try_set(false);
                            saved_notice.try_set(true);
                        }
                    },
                    Err(error) => {
                        let title = match action {
                            Action::Save => "notifications.save_draft",
                            Action::Send => "notifications.send_message",
                        };
                        store.report(title, error);
                    }
                }
            });
        });
    };

    let save_action = submit.clone();
    let send_action = submit;

    let fields_for_attach = fields.clone();
    let attach_files = move || {
        if busy.get_untracked() {
            return;
        }
        let attachments_sig = fields_for_attach.attachments;
        let next_id_store = fields_for_attach.next_attachment_id;
        spawn(async move {
            let dialog = OpenDialog::files()
                .multiple(true)
                .title(nsh_core::t!("compose.attach").to_string());
            let Ok(Some(paths)) = pick_paths(dialog).await else {
                return;
            };
            for path in paths {
                add_attachment_from_path(
                    path,
                    attachments_sig,
                    next_id_store,
                    issue,
                    dirty,
                    saved_notice,
                )
                .await;
            }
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

    let priority_sig = fields.priority;
    let receipt_sig = fields.request_receipt;
    let priority_label = move || match priority_sig.get() {
        Some(Priority::High) => nsh_core::t!("compose.priority.high"),
        Some(Priority::Low) => nsh_core::t!("compose.priority.low"),
        None => nsh_core::t!("compose.priority.normal"),
    };

    let top_toolbar = view()
        .flex_row()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap_2()
        .px_5()
        .py_2p5()
        .border_b(px(1.0))
        .border_color(move || nsh_base::theme().border)
        .bg(move || nsh_base::theme().background)
        .child(
            view()
                .flex_row()
                .items_center()
                .gap_2()
                .child(
                    ui::sized_icon_label_button(
                        Variant::Primary,
                        ButtonSize::Sm,
                        Icon::Send,
                        tr("compose.send"),
                    )
                    .busy(move || pending.get() == Some(Action::Send))
                    .disabled(busy)
                    .on_press(move || send_action(Action::Send)),
                )
                .child(
                    ui::sized_icon_label_button(
                        Variant::Outline,
                        ButtonSize::Sm,
                        Icon::Drafts,
                        tr("compose.save"),
                    )
                    .busy(move || pending.get() == Some(Action::Save))
                    .disabled(busy)
                    .on_press(move || save_action(Action::Save)),
                )
                .child(
                    ui::sized_icon_label_button(
                        Variant::Ghost,
                        ButtonSize::Sm,
                        Icon::Paperclip,
                        tr("compose.add_attachment"),
                    )
                    .disabled(busy)
                    .on_press(attach_files),
                )
                .child(when(saved_notice, || {
                    text(tr("compose.draft_saved_inline"))
                        .text_xs()
                        .text_color(move || nsh_base::theme().muted_foreground)
                })),
        )
        .child(
            view()
                .flex_row()
                .items_center()
                .gap_2()
                .child(extensions.render_slot_with(SlotId::ComposeToolbar, compose_ctx))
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
                            move || {
                                if md_preview.get() {
                                    nsh_core::t!("compose.markdown.hide_preview")
                                } else {
                                    nsh_core::t!("compose.markdown.show_preview")
                                }
                            },
                        )
                        .on_press(move || md_preview.update(|open| *open = !*open))
                    },
                ))
                .child(
                    ui::trailing_menu(ui::menu_button(priority_label, tr("compose.priority")))
                        .child(ui::check_menu_item(
                            tr("compose.priority.normal"),
                            move || priority_sig.get().is_none(),
                            move || {
                                priority_sig.set(None);
                                mark_dirty();
                            },
                        ))
                        .child(ui::check_menu_item(
                            tr("compose.priority.high"),
                            move || priority_sig.get() == Some(Priority::High),
                            move || {
                                priority_sig.set(Some(Priority::High));
                                mark_dirty();
                            },
                        ))
                        .child(ui::check_menu_item(
                            tr("compose.priority.low"),
                            move || priority_sig.get() == Some(Priority::Low),
                            move || {
                                priority_sig.set(Some(Priority::Low));
                                mark_dirty();
                            },
                        ))
                        .child(ui::menu_separator())
                        .child(ui::check_menu_item(
                            tr("compose.request_receipt"),
                            move || receipt_sig.get(),
                            move || {
                                receipt_sig.update(|v| *v = !*v);
                                mark_dirty();
                            },
                        )),
                ),
        );

    let sender_row = sender_header_row(fields.sender, prepared.senders, busy, mark_dirty);

    let show_cc = fields.show_cc;
    let show_bcc = fields.show_bcc;
    let cc_bcc_toggles = view()
        .flex_row()
        .items_center()
        .gap_1()
        .child(when(
            move || !show_cc.get(),
            move || {
                ui::sized_button(Variant::Ghost, ButtonSize::Xs, tr("compose.cc"))
                    .on_press(move || show_cc.set(true))
            },
        ))
        .child(when(
            move || !show_bcc.get(),
            move || {
                ui::sized_button(Variant::Ghost, ButtonSize::Xs, tr("compose.bcc"))
                    .on_press(move || show_bcc.set(true))
            },
        ))
        .into_element();

    let to_row = recipient_header_row(
        store,
        "compose.to",
        fields.to_chips,
        fields.to_input,
        busy,
        mark_dirty,
        Some(cc_bcc_toggles),
    );
    let cc_row = when(show_cc, move || {
        recipient_header_row(
            store,
            "compose.cc",
            fields.cc_chips,
            fields.cc_input,
            busy,
            mark_dirty,
            None,
        )
    });
    let bcc_row = when(show_bcc, move || {
        recipient_header_row(
            store,
            "compose.bcc",
            fields.bcc_chips,
            fields.bcc_input,
            busy,
            mark_dirty,
            None,
        )
    });

    let subject_sig = fields.subject;
    let subject_row = ui::compose_header_row(
        tr("compose.subject"),
        ui::inline_header_input(
            subject_sig,
            "compose.subject",
            None,
            move || busy.get(),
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
    );

    let attachments_sig = fields.attachments;
    let attachment_bar = when(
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
                        let f = file.get_untracked();
                        let file_id = f.id;
                        let size_str = if f.size > 0 {
                            SharedString::from(format_file_size(f.size))
                        } else {
                            SharedString::from(nsh_core::t!("compose.attachment_quoted"))
                        };
                        ui::attachment_chip(
                            f.name,
                            size_str,
                            f.removable,
                            move || busy.get(),
                            move || {
                                attachments_sig.update(|list| list.retain(|it| it.id != file_id));
                                mark_dirty();
                            },
                        )
                    },
                ))
        },
    );

    let risky_attachment_ids = computed(move || {
        attachments_sig.with(|list| {
            list.iter()
                .filter(|f| is_outgoing_attachment_risky(&f.attachment))
                .map(|f| f.id)
                .collect::<Vec<_>>()
        })
    });
    let attachment_security_bar = when(
        move || risky_attachment_ids.with(|ids| !ids.is_empty()),
        move || {
            let count = risky_attachment_ids.with(Vec::len);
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
                                nsh_core::t!("compose.attachment_security_warning", count = count)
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
                    .on_press(move || {
                        let drop_ids = risky_attachment_ids.get_untracked();
                        attachments_sig.update(|list| {
                            list.retain(|f| !drop_ids.contains(&f.id));
                        });
                        mark_dirty();
                    }),
                )
        },
    );

    let rich_doc_for_bar = fields.rich_doc.clone();
    let rich_doc_for_view = fields.rich_doc.clone();
    let md_sig = fields.markdown;
    let editor_area =
        dynamic(move || match editor_mode.get() {
            EditorMode::RichText => {
                let doc_bar = rich_doc_for_bar.clone();
                let doc_view = rich_doc_for_view.clone();
                view()
                    .flex_1()
                    .min_h(px(0.0))
                    .child(ui::format_toolbar(doc_bar, selection_rev, move || {
                        busy.get()
                    }))
                    .child(view().flex_1().min_h(px(0.0)).child(ui::rich_text_editor(
                        doc_view,
                        tr("compose.body_placeholder"),
                        move || !busy.get(),
                        mark_dirty,
                        move || selection_rev.update(|r| *r = r.wrapping_add(1)),
                    )))
                    .into_element()
            }
            EditorMode::Markdown => view()
                .flex_1()
                .min_h(px(0.0))
                .flex_row()
                .child(view().flex_1().min_w(px(0.0)).min_h(px(0.0)).child(
                    ui::markdown_source_editor(
                        md_sig,
                        tr("compose.markdown.placeholder"),
                        move || busy.get(),
                        mark_dirty,
                    ),
                ))
                .child(when(md_preview, move || {
                    view()
                        .flex_1()
                        .min_w(px(0.0))
                        .min_h(px(0.0))
                        .border_l(px(1.0))
                        .border_color(move || nsh_base::theme().border)
                        .bg(move || nsh_base::theme().sidebar.opacity(0.4))
                        .child(ui::markdown_preview(move || md_sig.get()))
                }))
                .into_element(),
        });

    // What is wrong shows under what it is about: a recipient problem under
    // the recipient rows, an attachment problem under the attachments.
    let issue_row = move |recipients: bool| {
        when(
            move || {
                issue.with(|current| {
                    current
                        .as_ref()
                        .is_some_and(|issue| issue.about_recipients() == recipients)
                })
            },
            move || {
                ui::compose_header_row(
                    SharedString::default(),
                    ui::inline_error(move || {
                        issue.with(|err| err.as_ref().map(Issue::text).unwrap_or_default())
                    }),
                    None,
                )
            },
        )
    };

    view()
        .flex_1()
        .min_h(px(0.0))
        .bg(move || nsh_base::theme().background)
        .child(top_toolbar)
        .child(sender_row)
        .child(to_row)
        .child(cc_row)
        .child(bcc_row)
        .child(issue_row(true))
        .child(subject_row)
        .child(attachment_bar)
        .child(attachment_security_bar)
        .child(issue_row(false))
        .child(editor_area)
        .child(quote.map(quote_collapsible))
        .child(extensions.render_slot_with(SlotId::ComposeFooter, compose_ctx))
}

/// Full-row clickable dropdown for choosing the sender account/identity.
fn sender_header_row(
    selected: Signal<ComposeSender>,
    senders: Vec<ComposeSender>,
    busy: Signal<bool>,
    edit: impl Fn() + Copy + 'static,
) -> impl IntoElement {
    let address = move || selected.with(|sender| sender.address.clone());
    let trigger =
        ui::dropdown_field_trigger(address, tr("compose.choose_sender"), move || !busy.get());
    let control = ui::menu(trigger, false).children(senders.into_iter().map(|sender| {
        let identity = sender.identity;
        let addr = sender.address.clone();
        ui::check_menu_item(
            move || addr.to_string(),
            move || selected.with(|current| current.identity == identity),
            move || {
                if !busy.get_untracked()
                    && selected.with_untracked(|current| current.identity != identity)
                {
                    selected.set(sender.clone());
                    edit();
                }
            },
        )
    }));

    ui::compose_header_row(tr("compose.from"), control, None)
}

/// Recipient input row with chips, delimiter auto-commit, and live contact autocomplete.
fn recipient_header_row(
    store: Store,
    label_key: &'static str,
    chips: Signal<Vec<Correspondent>>,
    input_sig: Signal<String>,
    busy: Signal<bool>,
    edit: impl Fn() + Copy + 'static,
    trailing: Option<AnyElement>,
) -> impl IntoElement {
    let suggestions = signal(Vec::<ContactSuggestion>::new());
    let selected_idx = signal(0_usize);
    let focused = signal(false);
    let input_ref = element_ref();
    let query_seq = stored(0_u64);

    let clear_suggestions = move || {
        suggestions.set(Vec::new());
        selected_idx.set(0);
    };

    let refresh_suggestions = move |raw: String| {
        let trimmed = raw.trim().to_owned();
        if trimmed.is_empty() {
            clear_suggestions();
            return;
        }
        let seq = query_seq.with(|n| {
            *n = n.wrapping_add(1);
            *n
        });
        spawn(async move {
            let found = store.suggest_contacts(trimmed, 8).await;
            if query_seq.get() != seq {
                return;
            }
            let filtered: Vec<ContactSuggestion> = chips.with_untracked(|existing| {
                found
                    .into_iter()
                    .filter(|cand| {
                        !existing
                            .iter()
                            .any(|e| e.address.eq_ignore_ascii_case(&cand.address))
                    })
                    .collect()
            });
            suggestions.try_set(filtered);
            selected_idx.try_set(0);
        });
    };

    effect(move || {
        if !focused.get() || suggestions.with(Vec::is_empty) {
            return;
        }
        let opts = KeyOptions {
            when: When::Always,
            repeat: true,
            for_focus: true,
            ..Default::default()
        };
        let step = move |delta: isize| {
            let len = suggestions.with_untracked(Vec::len);
            if len == 0 {
                return;
            }
            selected_idx.update(|idx| {
                let cur = (*idx).min(len - 1);
                *idx = if delta >= 0 {
                    (cur + 1) % len
                } else if cur == 0 {
                    len - 1
                } else {
                    cur - 1
                };
            });
        };
        for key in ["down", "ctrl+n"] {
            on_key_with(key, opts, move |_| step(1));
        }
        for key in ["up", "ctrl+p"] {
            on_key_with(key, opts, move |_| step(-1));
        }
    });

    effect(move || {
        if !focused.get()
            || busy.get()
            || !input_sig.with(String::is_empty)
            || chips.with(Vec::is_empty)
        {
            return;
        }
        let opts = KeyOptions {
            when: When::Always,
            repeat: true,
            for_focus: true,
            ..Default::default()
        };
        on_key_with("backspace", opts, move |_| {
            let mut removed = false;
            chips.update(|list| {
                if list.pop().is_some() {
                    removed = true;
                }
            });
            if removed {
                edit();
            }
        });
    });

    let commit_token = move |raw: &str| {
        if let Ok(parsed) = parse_recipient_tokens(raw, &[], label_key)
            && !parsed.is_empty()
        {
            chips.update(|list| {
                for person in parsed {
                    if !list
                        .iter()
                        .any(|e| e.address.eq_ignore_ascii_case(&person.address))
                    {
                        list.push(person);
                    }
                }
            });
            input_sig.set(String::new());
            clear_suggestions();
            edit();
        }
    };

    let on_change = move |next: String| {
        if next.contains([',', ';', '，', '；', '\n']) {
            let mut parts = next.split([',', ';', '，', '；', '\n']).collect::<Vec<_>>();
            let tail = parts.pop().unwrap_or_default().to_owned();
            let head = parts.join(",");
            commit_token(&head);
            input_sig.set(tail.clone());
            refresh_suggestions(tail);
            edit();
        } else {
            input_sig.set(next.clone());
            refresh_suggestions(next);
            edit();
        }
    };

    let on_submit = move || {
        let picked = suggestions.with_untracked(|list| {
            let idx = selected_idx.get_untracked();
            list.get(idx).or_else(|| list.first()).cloned()
        });
        if let Some(suggestion) = picked {
            add_suggestion(
                chips,
                input_sig,
                suggestions,
                selected_idx,
                input_ref,
                suggestion,
                edit,
            );
            return;
        }
        let raw = input_sig.get_untracked();
        commit_token(&raw);
        input_ref.focus();
    };
    let chip_and_input = view()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap_1p5()
        .child(each(
            move || chips.get(),
            |person: &Correspondent| person.address.to_lowercase(),
            move |person, _| {
                let p = person.get_untracked();
                let addr = p.address.clone();
                let name = p.name.as_deref().map(str::trim).filter(|n| !n.is_empty());
                let (label, detail) = match name {
                    Some(name) => (
                        SharedString::from(name.to_owned()),
                        SharedString::from(format!("{name} <{}>", p.address)),
                    ),
                    None => {
                        let address = SharedString::from(p.address.clone());
                        (address.clone(), address)
                    }
                };
                ui::recipient_chip(
                    label,
                    detail,
                    move || busy.get(),
                    move || {
                        chips.update(|list| {
                            list.retain(|item| !item.address.eq_ignore_ascii_case(&addr));
                        });
                        edit();
                    },
                )
            },
        ))
        .child(
            ui::inline_header_input(
                input_sig,
                label_key,
                Some("compose.recipient_placeholder"),
                move || busy.get(),
                on_change,
                on_submit,
            )
            .element_ref(&input_ref)
            .on_focus(move || focused.set(true))
            .on_blur(move || focused.set(false)),
        );

    view()
        .child(ui::compose_header_row(
            tr(label_key),
            chip_and_input,
            trailing,
        ))
        .child(ui::recipient_suggestions_popover(
            input_ref,
            move || suggestions.with(|list| !list.is_empty()),
            clear_suggestions,
            each(
                move || suggestions.get(),
                |s: &ContactSuggestion| s.address.to_lowercase(),
                move |item, idx| {
                    let cand = item.get_untracked();
                    let name = cand
                        .name
                        .as_deref()
                        .map(str::trim)
                        .filter(|n| !n.is_empty())
                        .map(|n| SharedString::from(n.to_owned()));
                    let address = SharedString::from(cand.address.clone());
                    let pick_cand = cand.clone();
                    ui::recipient_suggestion_option(
                        name,
                        address,
                        move || selected_idx.get() == idx.get(),
                        move || selected_idx.set(idx.get_untracked()),
                        move || {
                            add_suggestion(
                                chips,
                                input_sig,
                                suggestions,
                                selected_idx,
                                input_ref,
                                pick_cand.clone(),
                                edit,
                            );
                        },
                    )
                },
            ),
        ))
}

fn add_suggestion(
    chips: Signal<Vec<Correspondent>>,
    input_sig: Signal<String>,
    suggestions: Signal<Vec<ContactSuggestion>>,
    selected_idx: Signal<usize>,
    input_ref: ElementRef,
    suggestion: ContactSuggestion,
    edit: impl Fn() + Copy,
) {
    chips.update(|list| {
        if !list
            .iter()
            .any(|e| e.address.eq_ignore_ascii_case(&suggestion.address))
        {
            list.push(Correspondent {
                name: suggestion.name.clone(),
                address: suggestion.address.clone(),
            });
        }
    });
    input_sig.set(String::new());
    suggestions.set(Vec::new());
    selected_idx.set(0);
    input_ref.focus();
    edit();
}

async fn add_attachment_from_path(
    path: PathBuf,
    attachments: Signal<Vec<AttachedFile>>,
    next_id: Stored<u64>,
    issue: Signal<Option<Issue>>,
    dirty: Signal<bool>,
    saved_notice: Signal<bool>,
) {
    let name: SharedString = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("attachment")
        .to_owned()
        .into();
    let read_path = path.clone();
    let bytes = match blocking(move || std::fs::read(&read_path)).await {
        Ok(Ok(data)) => data,
        Ok(Err(_)) | Err(_) => {
            issue.try_set(Some(Issue::AttachmentReadFailed(name)));
            return;
        }
    };
    if bytes.len() > MAX_ATTACHMENT_BYTES {
        issue.try_set(Some(Issue::AttachmentTooLarge(name)));
        return;
    }
    let size = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
    let id = next_id.with(|n| {
        let current = *n;
        *n = n.wrapping_add(1);
        current
    });
    let file = AttachedFile {
        id,
        name: name.clone(),
        size,
        removable: true,
        attachment: NewAttachment {
            name: name.to_string(),
            mime_type: String::new(),
            content_id: None,
            content: AttachmentContent::Bytes(Bytes(bytes)),
        },
    };
    batch(|| {
        attachments.update(|list| list.push(file));
        dirty.try_set(true);
        saved_notice.try_set(false);
        issue.try_set(None);
    });
}

fn outgoing_attachment_report(att: &NewAttachment) -> fluxmail_proto::AttachmentSecurityReport {
    let pseudo = fluxmail_proto::Attachment {
        part: fluxmail_proto::PartId(String::new()),
        name: Some(att.name.clone()),
        mime_type: att.mime_type.clone(),
        size: match &att.content {
            AttachmentContent::Bytes(b) => u64::try_from(b.0.len()).unwrap_or(u64::MAX),
            AttachmentContent::Part { .. } | AttachmentContent::Message(_) => 0,
        },
        content_id: att.content_id.clone(),
        inline: att.content_id.is_some(),
        location: fluxmail_proto::AttachmentLocation::LocalMessage,
    };
    match &att.content {
        AttachmentContent::Bytes(b) => {
            crate::attachment_security::inspect_attachment_bytes(&pseudo, &b.0, false)
        }
        AttachmentContent::Part { .. } | AttachmentContent::Message(_) => {
            crate::attachment_security::inspect_attachment_metadata(&pseudo)
        }
    }
}

fn is_outgoing_attachment_risky(att: &NewAttachment) -> bool {
    let report = outgoing_attachment_report(att);
    crate::attachment_security::evaluate_action(&report, fluxmail_proto::AttachmentAction::Forward)
        != crate::attachment_security::PolicyDecision::Allow
}

async fn check_outgoing_attachments_blocked(
    draft: &Draft,
    extensions: crate::extensions::Extensions,
) -> bool {
    for att in &draft.attachments {
        let mut report = outgoing_attachment_report(att);
        if let AttachmentContent::Bytes(bytes) = &att.content {
            let input = crate::extensions::AttachmentInspectionInput {
                message_id: 0,
                part: SharedString::default(),
                name: Some(SharedString::from(att.name.clone())),
                declared_mime: SharedString::from(att.mime_type.clone()),
                detected_mime: report.detected_mime.clone().map(SharedString::from),
                sha256: report.sha256.clone().map(SharedString::from),
                size: u64::try_from(bytes.0.len()).unwrap_or(u64::MAX),
                is_partial: false,
                bytes: Rc::from(bytes.0.as_slice()),
                action: fluxmail_proto::AttachmentAction::Forward,
            };
            report = extensions.run_security_inspectors(input, report).await;
        }
        if crate::attachment_security::evaluate_action(
            &report,
            fluxmail_proto::AttachmentAction::Forward,
        ) == crate::attachment_security::PolicyDecision::Deny
        {
            return true;
        }
    }
    false
}

fn quote_collapsible(quote: Rc<Draft>) -> impl IntoElement {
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
            let preview = quote
                .text
                .as_deref()
                .unwrap_or_default()
                .trim_start_matches('\n');
            scroll()
                .max_h(px(160.0))
                .child(ui::note(SharedString::from(Arc::<str>::from(preview))))
        }))
}

fn new_draft(compose: ComposeId, account: AccountId) -> Draft {
    Draft {
        compose,
        account,
        identity: None,
        to: Vec::new(),
        cc: Vec::new(),
        bcc: Vec::new(),
        subject: String::new(),
        text: None,
        html: None,
        attachments: Vec::new(),
        reply_of: None,
        forward_of: None,
        request_receipt: false,
        protection: None,
        dsn: None,
        require_tls: false,
        priority: None,
        sensitivity: None,
        reply_to: None,
        headers: Vec::new(),
        invitation: None,
        deliver_by: None,
    }
}

fn collect_field_recipients(
    chips: Signal<Vec<Correspondent>>,
    input: Signal<String>,
    original: &[Correspondent],
    field: &'static str,
) -> Result<Vec<Correspondent>, Issue> {
    let mut out = chips.get_untracked();
    let pending = input.with_untracked(|raw| parse_recipient_tokens(raw, original, field))?;
    for person in pending {
        if !out
            .iter()
            .any(|e| e.address.eq_ignore_ascii_case(&person.address))
        {
            out.push(person);
        }
    }
    Ok(out)
}

fn parse_recipient_tokens(
    input: &str,
    original: &[Correspondent],
    field: &'static str,
) -> Result<Vec<Correspondent>, Issue> {
    input
        .split([',', ';', '，', '；', '\n', '\r'])
        .map(str::trim)
        .filter(|token| !token.is_empty())
        .map(|token| {
            let (explicit_name, addr_str) = split_display_address(token);
            let parsed = EmailAddress::parse(addr_str).map_err(|_| Issue::InvalidAddress(field))?;
            let valid_local = addr_str.split_once('@').is_some_and(|(local, _)| {
                local.split('.').all(|atom| {
                    !atom.is_empty()
                        && atom.chars().all(|ch| {
                            ch.is_alphanumeric()
                                || "!#$%&'*+-/=?^_`{|}~".contains(ch)
                                || (!ch.is_ascii() && !ch.is_whitespace() && !ch.is_control())
                        })
                })
            });
            if !valid_local {
                return Err(Issue::InvalidAddress(field));
            }
            let name = explicit_name.or_else(|| {
                original
                    .iter()
                    .find(|person| person.address.trim().eq_ignore_ascii_case(addr_str))
                    .and_then(|person| person.name.clone())
            });
            Ok(Correspondent {
                name,
                address: parsed.into(),
            })
        })
        .collect()
}

fn split_display_address(token: &str) -> (Option<String>, &str) {
    if let (Some(open), Some(close)) = (token.find('<'), token.rfind('>'))
        && open < close
    {
        let name = token.get(..open).map(str::trim).unwrap_or_default();
        let addr = token
            .get(open + 1..close)
            .map(str::trim)
            .unwrap_or_default();
        let cleaned_name = name.trim_matches('"').trim();
        return (
            (!cleaned_name.is_empty()).then(|| cleaned_name.to_owned()),
            addr,
        );
    }
    (None, token)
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
    use fluxmail_proto::{MessageId, PartId};

    use super::*;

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
