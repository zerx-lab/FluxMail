//! Public modular UI composition & hot-update bridge (`fluxmail/native`).
//!
//! Exposes:
//! 1. [`AppProvider`] — mounts the core protocol store, preferences, navigation,
//!    and extension registry for custom shells or standalone module trees.
//! 2. Standalone low-coupled UI surface modules (`WorkbenchModule`, `MailModule`,
//!    `MailSidebarModule`, `MailListModule`, `MailReaderModule`, `ContactsModule`,
//!    `AttachmentsModule`,
//!    `SettingsModule`, `AccountsSettingsModule`, `AppearanceSettingsModule`,
//!    `WelcomeModule`, `ComposeModule`, `TaskBellModule`, `AddAccountDialogModule`).
//! 3. Declarative hot-swappable extension components (`ExtensionSlot`,
//!    `SurfaceOverride`, `WorkspacePlace`, `SettingsSectionExt`, `CommandExt`)
//!    whose registrations automatically clean up or hot-swap on unmount / HMR.
//! 4. Typed host modules (`FluxMailStore`, `FluxMailNav`, `FluxMailPrefs`,
//!    `ExtensionHost`) for TSX / `.nshpkg` dynamic bundles to query/command the
//!    mail engine over `fluxmail_proto` JSON without coupling to engine internals.

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    pin::pin,
    rc::Rc,
    task::Poll,
    thread::LocalKey,
};

use fluxmail_proto::{
    AttachmentChange, Command as ProtoCommand, Event as ProtoEvent, MailboxId, Query as ProtoQuery,
};
use nsh_base::theme;
use nsh_core::{JsonValue, prelude::*};

use crate::{
    backend,
    extensions::{
        ActivityPlacement, AttachmentInspectionInput, AttachmentSecurityInspectorRegistration,
        CommandRegistration, ExtensionId, ExtensionToken, Extensions, SettingsSectionRegistration,
        SlotContext, SlotId, SurfaceId, TranslationOutcome, TranslationPayload,
        TranslatorRegistration, WorkspaceRegistration, ensure_extensions,
    },
    nav::{AddStep, ComposeRequest, Mailbox, Nav, SettingsSection, Tab, ensure_nav},
    pages,
    store::{
        Language, Load, Preferences, Store, ThemeMode, TranslationTarget, describe, try_use_store,
    },
    ui::{self, Icon},
};

type JsEventListenerList = Rc<RefCell<Vec<(u64, Callback<JsonValue>)>>>;

/// The requests extension components still have to answer, by request id.
type Unanswered<T> = RefCell<HashMap<u64, async_channel::Sender<Result<T, String>>>>;

#[derive(Clone)]
struct ActiveApp {
    store: Store,
    nav: Nav,
    prefs: Preferences,
    extensions: Extensions,
    next_js_listener: Rc<Cell<u64>>,
    js_listeners: JsEventListenerList,
}

thread_local! {
    static NEXT_ACTIVE_APP_ID: Cell<u64> = const { Cell::new(1) };
    static ACTIVE_APPS: RefCell<Vec<(u64, ActiveApp)>> = const { RefCell::new(Vec::new()) };
    static NEXT_TRANSLATION_REQUEST_ID: Cell<u64> = const { Cell::new(1) };
    static PENDING_TRANSLATIONS: Unanswered<TranslationOutcome> = RefCell::new(HashMap::new());
    static NEXT_SECURITY_REQUEST_ID: Cell<u64> = const { Cell::new(1) };
    static PENDING_SECURITY_INSPECTIONS: Unanswered<fluxmail_proto::AttachmentSecurityReport> =
        RefCell::new(HashMap::new());
}

/// Forgets a request once its caller has the answer or gives up.
struct Forget<T: 'static> {
    unanswered: &'static LocalKey<Unanswered<T>>,
    request_id: u64,
}

impl<T: 'static> Drop for Forget<T> {
    fn drop(&mut self) {
        self.unanswered
            .try_with(|map| map.borrow_mut().remove(&self.request_id))
            .ok();
    }
}

/// Asks an extension component through `emit`, which gets the request's id,
/// and waits until `ExtensionHost` hands over the answer. None once the
/// component unmounts, which closes `mounted`.
async fn ask_component<T: 'static>(
    unanswered: &'static LocalKey<Unanswered<T>>,
    next_id: &'static LocalKey<Cell<u64>>,
    mounted: async_channel::Receiver<()>,
    emit: impl FnOnce(u64),
) -> Option<Result<T, String>> {
    // Its scope is gone: nobody would hear the request.
    if mounted.is_closed() {
        return None;
    }
    let request_id = next_id.with(|cell| {
        let current = cell.get();
        cell.set(current.saturating_add(1));
        current
    });
    let (tx, rx) = async_channel::bounded(1);
    unanswered.with(|map| map.borrow_mut().insert(request_id, tx));
    let _forget = Forget {
        unanswered,
        request_id,
    };
    emit(request_id);
    let mut answer = pin!(rx.recv());
    let mut unmounted = pin!(mounted.recv());
    std::future::poll_fn(|cx| match answer.as_mut().poll(cx) {
        Poll::Ready(answer) => Poll::Ready(answer.ok()),
        Poll::Pending => unmounted.as_mut().poll(cx).map(|_| None),
    })
    .await
}
/// Registers `(store, nav, prefs, extensions)` as the active host on this engine
/// thread for the lifetime of the current reactive owner, forwarding live
/// protocol events to any attached TSX listeners.
pub(crate) fn bind_active_app(store: Store, nav: Nav, prefs: Preferences, extensions: Extensions) {
    let app_id = NEXT_ACTIVE_APP_ID.with(|cell| {
        let id = cell.get();
        cell.set(id.saturating_add(1));
        id
    });
    let js_listeners: JsEventListenerList = Rc::new(RefCell::new(Vec::new()));
    let forward_target = Rc::clone(&js_listeners);
    let sub_id = store.subscribe_events(move |event: &ProtoEvent| {
        let listeners = forward_target.borrow();
        if listeners.is_empty() {
            return;
        }
        let callbacks: Vec<Callback<JsonValue>> =
            listeners.iter().map(|(_, cb)| cb.clone()).collect();
        drop(listeners);
        let snapshot = store.extension_outbox(event);
        forward_event(snapshot.as_ref().unwrap_or(event), |payload| {
            for cb in &callbacks {
                cb.post(payload.clone());
            }
        });
    });
    let active = ActiveApp {
        store,
        nav,
        prefs,
        extensions,
        next_js_listener: Rc::new(Cell::new(1)),
        js_listeners,
    };
    ACTIVE_APPS.with(|stack| stack.borrow_mut().push((app_id, active)));
    cleanup(move || {
        store.unsubscribe_event(sub_id);
        ACTIVE_APPS.with(|stack| {
            stack.borrow_mut().retain(|(id, _)| *id != app_id);
        });
    });
}

fn with_active_app<R>(f: impl FnOnce(&ActiveApp) -> R) -> Result<R, String> {
    ACTIVE_APPS.with(|stack| {
        let borrowed = stack.borrow();
        let (_, app) = borrowed
            .last()
            .ok_or_else(|| "no active FluxMail AppProvider on this engine thread".to_owned())?;
        let cloned = app.clone();
        drop(borrowed);
        Ok(f(&cloned))
    })
}

pub(crate) fn active_store() -> Option<Store> {
    with_active_app(|app| app.store).ok()
}

pub(crate) fn active_nav() -> Option<Nav> {
    with_active_app(|app| app.nav).ok()
}

pub(crate) fn active_preferences() -> Option<Preferences> {
    with_active_app(|app| app.prefs).ok()
}

pub(crate) fn active_extensions() -> Option<Extensions> {
    with_active_app(|app| app.extensions).ok()
}

// ============================================================================
// 1. Root Provider & Standalone Composable UI Modules
// ============================================================================

/// Props for [`AppProvider`].
#[derive(Debug, Clone, PartialEq, Props)]
pub struct AppProviderProps {
    /// Uses an ephemeral in-memory secret store instead of the OS keychain
    /// (for previews, sandboxes, and headless tests).
    #[prop(default = false)]
    pub ephemeral: Prop<bool>,
    /// Renders the toast/banner notification layer above children.
    #[prop(default = true)]
    pub notifications: Prop<bool>,
    /// Custom UI layout or modules mounted inside the FluxMail context.
    pub children: Prop<Children>,
}

/// Provides `Store`, `Preferences`, `Nav`, and `Extensions` to a custom Rust or
/// TSX component tree so any standalone UI module or extension can be composed
/// freely without mounting the default [`crate::App`] shell.
#[component]
pub fn AppProvider(props: AppProviderProps) -> impl IntoElement {
    let ephemeral = props.ephemeral.get_untracked();
    let show_notifications = props.notifications;
    let root_provider = use_context::<Nav>().is_none();
    if root_provider {
        ui::provide_today();
    }
    pages::provide_book();
    let existing_store = try_use_store();
    let store = if let Some(existing) = existing_store {
        existing
    } else {
        #[cfg(not(target_arch = "wasm32"))]
        let open = if ephemeral {
            backend::open_ephemeral
        } else {
            backend::open_default
        };
        #[cfg(target_arch = "wasm32")]
        let open = {
            let _ = ephemeral;
            backend::open_default
        };
        let created = Store::start(open);
        provide_context(created);
        created
    };
    let prefs = if let Some(existing) = use_context::<Preferences>() {
        existing
    } else {
        let loaded = Preferences::load();
        provide_context(loaded);
        ui::appearance::apply(loaded);
        loaded
    };
    if existing_store.is_none() {
        store.follow_site_icons(prefs);
    }
    let nav = ensure_nav();
    pages::ensure_compose_cache(nav);
    pages::provide_label_dialogs();
    pages::provide_record_dialogs();
    pages::provide_workflows();
    pages::provide_offline();
    pages::provide_export_dialog();
    let extensions = ensure_extensions();
    let alerts = if let Some(existing) = crate::store::try_use_mail_alerts() {
        existing
    } else {
        let started = crate::store::MailAlerts::start(store, prefs, nav);
        provide_context(started);
        started
    };
    bind_active_app(store, nav, prefs, extensions);
    let mobile_root = root_provider && !is_desktop();
    if mobile_root {
        pages::provide_planner();
    }
    let over = mobile_root.then(pages::provide_over_pages);
    let hidden =
        move || nav.standalone_page().is_some() || over.is_some_and(|over| over.covering());

    view()
        .flex_1()
        .min_h(px(0.0))
        .text_color(move || theme().foreground)
        .child(ui::appearance::window_glass(prefs))
        .child(
            view()
                .flex_1()
                .min_h(px(0.0))
                .style_when(hidden, |style| style.hidden())
                .accessibility_elements_hidden(hidden)
                .child(props.children.get_untracked()),
        )
        .child(mobile_root.then(pages::add_account_dialog))
        .child(mobile_root.then(pages::over_pages))
        .child(root_provider.then(pages::standalone_mail_pages))
        .child(mobile_root.then(pages::mobile_compose_dialog))
        .children(
            mobile_root
                .then(pages::calendar_dialogs)
                .into_iter()
                .flatten(),
        )
        .child(root_provider.then(pages::contact_editor_overlay))
        .child(root_provider.then(pages::label_dialogs))
        .child(root_provider.then(pages::record_dialog))
        .child(root_provider.then(pages::workflow_dialog))
        .child(root_provider.then(pages::offline_dialog))
        .child(root_provider.then(pages::export_dialog))
        .child(mobile_root.then(|| {
            when(
                move || matches!(store.load(), Load::Ready),
                pages::mobile_commands,
            )
        }))
        .child(when(
            move || show_notifications.get(),
            move || ui::notification_layer(store.notifications(), None),
        ))
        .child(ui::macos_dynamic_island_window(alerts))
        .child(ui::windows_alert_panel_window(alerts))
}

/// Standalone desktop workbench module (titlebar, activity rail, tab strip,
/// command palette, and active tab surface).
#[component]
pub fn WorkbenchModule() -> impl IntoElement {
    pages::workbench_surface()
}

/// Standalone 3-column adaptive mail workspace module (sidebar + list + reader).
#[component]
pub fn MailModule() -> impl IntoElement {
    pages::mail_surface()
}

/// Standalone mailbox & account folder tree sidebar module.
#[component]
pub fn MailSidebarModule() -> impl IntoElement {
    pages::mail_sidebar_surface()
}

/// Standalone message list, filter bar, and search column module.
#[component]
pub fn MailListModule() -> impl IntoElement {
    pages::mail_list_surface()
}

/// Standalone message reader, attachment preview, and security inspection module.
#[component]
pub fn MailReaderModule() -> impl IntoElement {
    pages::mail_reader_surface()
}

/// Standalone contacts directory and live search module.
#[component]
pub fn ContactsModule() -> impl IntoElement {
    pages::contacts_surface()
}

/// Standalone attachment center, including previews and original-message navigation.
#[component]
pub fn AttachmentsModule() -> impl IntoElement {
    pages::attachment_center_with_picker(ensure_nav())
}

/// Standalone multi-section settings module.
#[component]
pub fn SettingsModule() -> impl IntoElement {
    pages::settings_tab_surface()
}

/// Standalone accounts management settings module.
#[component]
pub fn AccountsSettingsModule() -> impl IntoElement {
    pages::accounts_settings_surface()
}

/// Standalone close-window behavior and open-at-login settings module
/// (desktops).
#[component]
pub fn GeneralSettingsModule() -> impl IntoElement {
    pages::general_settings_surface()
}

/// Standalone theme, palette, language, and window glass settings module.
#[component]
pub fn AppearanceSettingsModule() -> impl IntoElement {
    pages::appearance_settings_surface()
}

/// Standalone new mail alert settings module.
#[component]
pub fn NotificationsSettingsModule() -> impl IntoElement {
    pages::notifications_settings_surface()
}

/// Standalone translation provider and target language settings module.
#[component]
pub fn TranslationSettingsModule() -> impl IntoElement {
    pages::translation_settings_surface()
}

/// Standalone onboarding welcome module. Off the desktops it hosts the
/// pages over the welcome as the app's welcome screen does.
#[component]
pub fn WelcomeModule() -> impl IntoElement {
    if is_desktop() {
        pages::welcome_panel_surface().into_element()
    } else {
        pages::welcome_surface().into_element()
    }
}

/// Props for [`ComposeModule`].
#[derive(Debug, Clone, PartialEq, Props)]
pub struct ComposeModuleProps {
    /// Optional initial recipient address (`"ada@example.com"`).
    pub to: Prop<Option<SharedString>>,
}

/// Events emitted by [`ComposeModule`].
#[derive(Debug, Clone, PartialEq, Event)]
pub enum ComposeModuleEvent {
    /// Emitted when the draft has been queued for delivery.
    Sent,
}

/// Standalone rich-text / Markdown message composer module.
#[component]
pub fn ComposeModule(
    props: ComposeModuleProps,
    scope: Scope<ComposeModuleEvent>,
) -> impl IntoElement {
    let request = match props.to.get_untracked() {
        Some(addr) if !addr.trim().is_empty() => ComposeRequest::NewTo(addr.to_string()),
        _ => ComposeRequest::New,
    };
    pages::compose_standalone(request, move || {
        scope.emit(ComposeModuleEvent::Sent);
    })
}

/// Standalone outgoing task & sync bell popover trigger module.
#[component]
pub fn TaskBellModule() -> impl IntoElement {
    pages::task_bell()
}

/// Standalone Add Account dialog module.
#[component]
pub fn AddAccountDialogModule() -> impl IntoElement {
    pages::add_account_dialog()
}

// ============================================================================
// 2. Declarative Hot-Swappable Extension Components (TSX + Rust)
// ============================================================================

/// Props for [`ExtensionSlot`].
#[derive(Clone, PartialEq, Props)]
pub struct ExtensionSlotProps {
    /// Target UI slot where `render` will be injected.
    pub slot: Prop<SlotId>,
    /// Stable extension contribution identifier (for hot-reload replacement).
    pub id: Prop<SharedString>,
    /// Ascending sort order within the slot (`0` by default).
    #[prop(default = 0)]
    pub order: Prop<i32>,
    /// Render callback invoked at the target slot with live [`SlotContext`].
    pub render: Prop<Option<Renderer<SlotContext>>>,
}

/// Declaratively injects UI into a named [`SlotId`] for as long as this
/// component remains mounted. Hot-reloading or unmounting automatically updates
/// or removes the injected UI without touching the host module.
#[component]
pub fn ExtensionSlot(props: ExtensionSlotProps) -> impl IntoElement {
    let extensions = ensure_extensions();
    let token_slot: Rc<RefCell<Option<ExtensionToken>>> = Rc::new(RefCell::new(None));
    let slot_for_effect = Rc::clone(&token_slot);
    effect(move || {
        let slot = props.slot.get();
        let id = ExtensionId::new(props.id.get().as_ref());
        let order = props.order.get();
        let next = props
            .render
            .get()
            .map(|renderer| extensions.register_slot_renderer(slot, id, order, renderer));
        *slot_for_effect.borrow_mut() = next;
    });
    cleanup(move || {
        token_slot.borrow_mut().take();
    });
    view()
}

/// Props for [`SurfaceOverride`].
#[derive(Clone, PartialEq, Props)]
pub struct SurfaceOverrideProps {
    /// Target surface (`"welcome"`, `"mailReader"`, `"contacts"`, `"compose"`,
    /// `"workbench"`, `"mailList"`, `"mailSidebar"`, `"settings"`, etc.).
    pub surface: Prop<SurfaceId>,
    /// Stable override identifier.
    pub id: Prop<SharedString>,
    /// Higher priority wins when multiple overrides target the same surface.
    #[prop(default = 0)]
    pub priority: Prop<i32>,
    /// Render callback replacing the target surface with live [`SlotContext`].
    pub render: Prop<Option<Renderer<SlotContext>>>,
}

/// Declaratively hot-swaps any built-in surface while mounted. Unmounting
/// immediately restores the underlying built-in surface with all ambient
/// `Store` and `MailWorkspace` state intact.
#[component]
pub fn SurfaceOverride(props: SurfaceOverrideProps) -> impl IntoElement {
    let extensions = ensure_extensions();
    let token_slot: Rc<RefCell<Option<ExtensionToken>>> = Rc::new(RefCell::new(None));
    let slot_for_effect = Rc::clone(&token_slot);
    effect(move || {
        let surface = props.surface.get();
        let id = ExtensionId::new(props.id.get().as_ref());
        let priority = props.priority.get();
        let next = props
            .render
            .get()
            .map(|renderer| extensions.override_surface_renderer(surface, id, priority, renderer));
        *slot_for_effect.borrow_mut() = next;
    });
    cleanup(move || {
        token_slot.borrow_mut().take();
    });
    view()
}

/// Props for [`WorkspacePlace`].
#[derive(Clone, PartialEq, Props)]
pub struct WorkspacePlaceProps {
    /// Stable workspace place identifier (used by tabs and navigation).
    pub id: Prop<SharedString>,
    /// Human-readable tab and activity-rail label.
    pub label: Prop<SharedString>,
    /// Icon displayed in the activity rail and tab strip.
    #[prop(default = Icon::Star)]
    pub icon: Prop<Icon>,
    /// Whether the icon sits in the top navigation group or above Settings.
    #[prop(default = ActivityPlacement::Top)]
    pub placement: Prop<ActivityPlacement>,
    /// Ascending sort order among extension workspaces.
    #[prop(default = 0)]
    pub order: Prop<i32>,
    /// Whether the workspace tab has a close button in the tab strip.
    #[prop(default = true)]
    pub closable: Prop<bool>,
    /// Optional keyboard shortcut chord (`"mod+4"`, `"mod+shift+a"`).
    pub shortcut: Prop<Option<SharedString>>,
    /// Render callback producing the workspace body when active.
    pub render: Prop<Option<Renderer<SlotContext>>>,
}

/// Declaratively registers a full workspace place in the desktop activity rail,
/// tab strip, mobile navigation stack, and `Cmd+K` command palette.
#[component]
pub fn WorkspacePlace(props: WorkspacePlaceProps) -> impl IntoElement {
    let extensions = ensure_extensions();
    let nav = ensure_nav();
    let token_slot: Rc<RefCell<Option<ExtensionToken>>> = Rc::new(RefCell::new(None));
    let slot_for_effect = Rc::clone(&token_slot);
    effect(move || {
        let id = ExtensionId::new(props.id.get().as_ref());
        let label = props.label.get();
        let icon = props.icon.get();
        let placement = props.placement.get();
        let order = props.order.get();
        let closable = props.closable.get();
        let shortcut = props.shortcut.get();
        let next = props.render.get().map(|renderer| {
            let mut reg = WorkspaceRegistration::with_renderer(id, label, icon, renderer)
                .placement(placement)
                .order(order)
                .closable(closable);
            if let Some(chord) = &shortcut {
                reg = reg.shortcut(chord.clone());
            }
            extensions.register_workspace(reg)
        });
        *slot_for_effect.borrow_mut() = next;
    });
    if let Some(chord) = props.shortcut.get_untracked() {
        let id_sig = props.id;
        on_key(chord.as_ref(), move |_| {
            let id = ExtensionId::new(id_sig.get_untracked().as_ref());
            nav.activate(Tab::Extension(id));
        });
    }
    cleanup(move || {
        token_slot.borrow_mut().take();
    });
    view()
}

/// Props for [`SettingsSectionExt`].
#[derive(Clone, PartialEq, Props)]
pub struct SettingsSectionExtProps {
    /// Stable settings section identifier.
    pub id: Prop<SharedString>,
    /// Section title shown in the settings sidebar/segmented control and header.
    pub label: Prop<SharedString>,
    /// Icon shown beside the section label.
    #[prop(default = Icon::Settings)]
    pub icon: Prop<Icon>,
    /// Ascending sort order after built-in sections.
    #[prop(default = 0)]
    pub order: Prop<i32>,
    /// Render callback producing the settings section body.
    pub render: Prop<Option<Renderer<SlotContext>>>,
}

/// Declaratively registers an additional section in Settings (desktop sidebar,
/// mobile segmented control, and `Cmd+K` command palette).
#[component]
pub fn SettingsSectionExt(props: SettingsSectionExtProps) -> impl IntoElement {
    let extensions = ensure_extensions();
    let token_slot: Rc<RefCell<Option<ExtensionToken>>> = Rc::new(RefCell::new(None));
    let slot_for_effect = Rc::clone(&token_slot);
    effect(move || {
        let id = ExtensionId::new(props.id.get().as_ref());
        let label = props.label.get();
        let icon = props.icon.get();
        let order = props.order.get();
        let next = props.render.get().map(|renderer| {
            let reg =
                SettingsSectionRegistration::with_renderer(id, label, icon, renderer).order(order);
            extensions.register_settings_section(reg)
        });
        *slot_for_effect.borrow_mut() = next;
    });
    cleanup(move || {
        token_slot.borrow_mut().take();
    });
    view()
}

/// Props for [`CommandExt`].
#[derive(Debug, Clone, PartialEq, Props)]
pub struct CommandExtProps {
    /// Stable command identifier.
    pub id: Prop<SharedString>,
    /// Command title shown in the `Cmd+K` command palette.
    pub title: Prop<SharedString>,
    /// Optional keyboard shortcut chord (`"mod+shift+m"`).
    pub shortcut: Prop<Option<SharedString>>,
    /// Whether the command is currently available.
    #[prop(default = true)]
    pub enabled: Prop<bool>,
    /// Optional check state displayed in the command palette.
    pub checked: Prop<Option<bool>>,
}

/// Events emitted by [`CommandExt`].
#[derive(Debug, Clone, PartialEq, Event)]
pub enum CommandExtEvent {
    /// Emitted when the user triggers the command from the palette or shortcut.
    Run,
}

/// Declaratively contributes a command to the `Cmd+K` Command Palette (and
/// optional keyboard shortcut) while mounted.
#[component]
pub fn CommandExt(props: CommandExtProps, scope: Scope<CommandExtEvent>) -> impl IntoElement {
    let extensions = ensure_extensions();
    let token_slot: Rc<RefCell<Option<ExtensionToken>>> = Rc::new(RefCell::new(None));
    let slot_for_effect = Rc::clone(&token_slot);
    let enabled_sig = props.enabled;
    let checked_sig = props.checked;
    effect(move || {
        let id = ExtensionId::new(props.id.get().as_ref());
        let title = props.title.get();
        let shortcut = props.shortcut.get();
        let mut reg = CommandRegistration::new(id, title, move || {
            scope.emit(CommandExtEvent::Run);
        })
        .available_when(move || enabled_sig.get())
        .checked_when(move || checked_sig.get());
        if let Some(chord) = &shortcut {
            reg = reg.shortcut(chord.clone());
        }
        let next = extensions.register_command(reg);
        *slot_for_effect.borrow_mut() = Some(next);
    });
    if let Some(chord) = props.shortcut.get_untracked() {
        on_key(chord.as_ref(), move |_| {
            if enabled_sig.get_untracked() {
                scope.emit(CommandExtEvent::Run);
            }
        });
    }
    cleanup(move || {
        token_slot.borrow_mut().take();
    });
    view()
}

/// Props for [`TranslatorProviderExt`].
#[derive(Debug, Clone, PartialEq, Props)]
pub struct TranslatorProviderExtProps {
    /// Stable provider identifier (for example `"deepl"`, `"openai"`, or
    /// `"google_free"` to hot-override the built-in free Google endpoint).
    pub id: Prop<SharedString>,
    /// Display label shown in Settings and the reader translation banner.
    pub label: Prop<SharedString>,
    /// Ascending sort order in the provider selector.
    #[prop(default = 0)]
    pub order: Prop<i32>,
}

/// Events emitted by [`TranslatorProviderExt`].
#[derive(Debug, Clone, PartialEq, Event)]
pub enum TranslatorProviderExtEvent {
    /// Emitted when the reader asks this provider to translate a batch of
    /// segments. The payload is `{ requestId, provider, source, target, texts }`.
    /// Finish the request by calling `ExtensionHost.resolveTranslation(requestId, result)`
    /// with one translation per text, or `ExtensionHost.rejectTranslation(requestId, message)`.
    /// It fails after two minutes without an answer, and once the component unmounts.
    #[args(request)]
    Translate(JsonValue),
}

/// Declaratively registers a runtime translation provider from TSX / `.nshpkg`
/// so new translation backends (or fixes to existing ones) can ship via silent
/// over-the-air updates without rebuilding the native binary.
#[component]
pub fn TranslatorProviderExt(
    props: TranslatorProviderExtProps,
    scope: Scope<TranslatorProviderExtEvent>,
) -> impl IntoElement {
    let extensions = ensure_extensions();
    let (unmount, mounted) = async_channel::bounded::<()>(1);
    let token_slot: Rc<RefCell<Option<ExtensionToken>>> = Rc::new(RefCell::new(None));
    let slot_for_effect = Rc::clone(&token_slot);
    effect(move || {
        let id_str = props.id.get();
        let id = ExtensionId::new(id_str.as_ref());
        let label = props.label.get();
        let order = props.order.get();
        let provider_key = id_str.to_string();
        let mounted = mounted.clone();
        let reg = TranslatorRegistration::new(id, label, move |payload: TranslationPayload| {
            let provider = provider_key.clone();
            let mounted = mounted.clone();
            async move {
                ask_component(
                    &PENDING_TRANSLATIONS,
                    &NEXT_TRANSLATION_REQUEST_ID,
                    mounted,
                    move |request_id| {
                        scope.emit(TranslatorProviderExtEvent::Translate(serde_json::json!({
                            "requestId": request_id,
                            "provider": provider,
                            "source": payload.source,
                            "target": payload.target,
                            "texts": payload.texts,
                        })));
                    },
                )
                .await
                .unwrap_or_else(|| Err(nsh_core::t!("translation.provider.silent")))
            }
        })
        .order(order);
        let next = extensions.register_translator(reg);
        *slot_for_effect.borrow_mut() = Some(next);
    });
    cleanup(move || {
        token_slot.borrow_mut().take();
        unmount.close();
    });
    view()
}

/// Props for [`AttachmentSecurityInspectorExt`].
#[derive(Debug, Clone, PartialEq, Props)]
pub struct AttachmentSecurityInspectorExtProps {
    /// Stable inspector identifier (e.g. `"clamav"`, `"yara"`, `"corp_dlp"`).
    pub id: Prop<SharedString>,
    /// Human-readable inspector label shown in security findings.
    pub label: Prop<SharedString>,
    /// Ascending execution order.
    #[prop(default = 0)]
    pub order: Prop<i32>,
}

/// Events emitted by [`AttachmentSecurityInspectorExt`].
#[derive(Debug, Clone, PartialEq, Event)]
pub enum AttachmentSecurityInspectorExtEvent {
    /// Emitted when FluxMail inspects an attachment before preview, save,
    /// external open, or forwarding. Finish by calling
    /// `ExtensionHost.resolveSecurityInspection(requestId, reportJson)`.
    #[args(request)]
    Inspect(JsonValue),
}

/// Declaratively registers a runtime attachment security inspector from TSX /
/// `.nshpkg` (antivirus, YARA, stego scanner, or enterprise DLP/CDR service).
#[component]
pub fn AttachmentSecurityInspectorExt(
    props: AttachmentSecurityInspectorExtProps,
    scope: Scope<AttachmentSecurityInspectorExtEvent>,
) -> impl IntoElement {
    let extensions = ensure_extensions();
    let (unmount, mounted) = async_channel::bounded::<()>(1);
    let token_slot: Rc<RefCell<Option<ExtensionToken>>> = Rc::new(RefCell::new(None));
    let slot_for_effect = Rc::clone(&token_slot);
    effect(move || {
        let id_str = props.id.get();
        let id = ExtensionId::new(id_str.as_ref());
        let label = props.label.get();
        let order = props.order.get();
        let inspector_key = id_str.to_string();
        let mounted = mounted.clone();
        let reg = AttachmentSecurityInspectorRegistration::new(
            id,
            label,
            move |input: AttachmentInspectionInput| {
                let inspector = inspector_key.clone();
                let mounted = mounted.clone();
                async move {
                    ask_component(
                        &PENDING_SECURITY_INSPECTIONS,
                        &NEXT_SECURITY_REQUEST_ID,
                        mounted,
                        move |request_id| {
                            scope.emit(AttachmentSecurityInspectorExtEvent::Inspect(
                                serde_json::json!({
                                    "requestId": request_id,
                                    "inspector": inspector,
                                    "messageId": input.message_id,
                                    "part": input.part.as_ref(),
                                    "name": input.name.as_deref(),
                                    "declaredMime": input.declared_mime.as_ref(),
                                    "detectedMime": input.detected_mime.as_deref(),
                                    "sha256": input.sha256.as_deref(),
                                    "size": input.size,
                                    "isPartial": input.is_partial,
                                    "action": input.action,
                                }),
                            ));
                        },
                    )
                    .await
                    .unwrap_or_else(|| Err("the inspector was unmounted".to_owned()))
                }
            },
        )
        .order(order);
        let next = extensions.register_security_inspector(reg);
        *slot_for_effect.borrow_mut() = Some(next);
    });
    cleanup(move || {
        token_slot.borrow_mut().take();
        unmount.close();
    });
    view()
}

// ============================================================================
// 3. Typed Imperative Protocol & Host Modules (`#[module]`)
// ============================================================================

// Preserve the old combined event only at the external boundary. Internal
// subscribers get one typed change, so a pin does not refresh the list twice.
fn forward_event(event: &ProtoEvent, mut post: impl FnMut(JsonValue)) {
    if let Ok(payload) = serde_json::to_value(event) {
        post(payload);
    }
    if matches!(
        event.attachment_change(),
        Some(AttachmentChange::Retention | AttachmentChange::RecentUsage)
    ) && let Ok(payload) = serde_json::to_value(ProtoEvent::AttachmentUsageChanged)
    {
        post(payload);
    }
}

fn bridge_query(query: JsonValue) -> Result<ProtoQuery, String> {
    let parsed =
        serde_json::from_value(query).map_err(|err| format!("invalid Query JSON: {err}"))?;
    match parsed {
        // Reject before dispatch: if JS reloads before the reply, no owner
        // can release the anonymous file or cancel the retention operation.
        // Native editors acquire both through the store's lease broker.
        ProtoQuery::StageAttachment { .. }
        | ProtoQuery::BeginAttachmentRetention
        | ProtoQuery::BeginAttachmentStage { .. }
        | ProtoQuery::AppendAttachmentStage { .. }
        | ProtoQuery::FinishAttachmentStage { .. }
        | ProtoQuery::StagedAttachmentProbe { .. } => {
            Err("attachment leases require a native session".to_owned())
        }
        other => Ok(other),
    }
}

#[cfg(test)]
mod attachment_bridge_tests {
    use super::*;

    #[test]
    fn raw_queries_cannot_acquire_attachment_leases_before_js_disposal() {
        use fluxmail_proto::Bytes;
        let token = "stage".to_owned();
        for query in [
            ProtoQuery::StageAttachment {
                bytes: Bytes(vec![3]),
            },
            ProtoQuery::BeginAttachmentRetention,
            ProtoQuery::BeginAttachmentStage { size: 1 },
            ProtoQuery::AppendAttachmentStage {
                token: token.clone(),
                offset: 0,
                bytes: Bytes(vec![1]),
            },
            ProtoQuery::FinishAttachmentStage {
                token: token.clone(),
            },
            ProtoQuery::StagedAttachmentProbe { token },
        ] {
            assert!(bridge_query(serde_json::to_value(query).unwrap()).is_err());
        }
        let read = ProtoQuery::Attachment {
            message: fluxmail_proto::MessageId::new(1),
            part: fluxmail_proto::PartId("2".into()),
            range: Some((0, 128)),
        };
        assert_eq!(
            bridge_query(serde_json::to_value(&read).unwrap()).unwrap(),
            read
        );
    }

    #[test]
    fn attachment_listeners_receive_the_old_notification_only_for_usage_changes() {
        for change in [
            AttachmentChange::Retention,
            AttachmentChange::RecentUsage,
            AttachmentChange::Availability,
        ] {
            let event = ProtoEvent::AttachmentChanged { change };
            let mut seen = Vec::new();
            forward_event(&event, |json| {
                seen.push(serde_json::from_value::<ProtoEvent>(json).unwrap())
            });
            let mut expected = vec![event];
            if change != AttachmentChange::Availability {
                expected.push(ProtoEvent::AttachmentUsageChanged);
            }
            assert_eq!(seen, expected);
        }
    }
}

/// Protocol-level mail store bridge for TSX extensions and hot-updated `.nshpkg`
/// bundles. Speaks `fluxmail_proto` (`Query`, `Response`, `Command`, `Event`) as
/// JSON values so new protocol capabilities work without recompiling native glue.
#[module]
pub struct FluxMailStore;

#[module]
impl FluxMailStore {
    /// Executes a public JSON query. Incremental staging is editor-owned.
    pub async fn query(query: JsonValue) -> Result<JsonValue, String> {
        let parsed = bridge_query(query)?;
        let store = with_active_app(|app| app.store)?;
        let response = store
            .query_raw(parsed)
            .await
            .map_err(|failure| describe(&failure).text().to_string())?;
        serde_json::to_value(&response)
            .map_err(|err| format!("failed to serialize Response: {err}"))
    }

    /// Executes any `fluxmail_proto::Command` serialized as JSON.
    pub async fn command(command: JsonValue) -> Result<(), String> {
        let parsed: ProtoCommand = serde_json::from_value(command)
            .map_err(|err| format!("invalid Command JSON: {err}"))?;
        let store = with_active_app(|app| app.store)?;
        store
            .send_raw(parsed)
            .await
            .map_err(|failure| describe(&failure).text().to_string())
    }

    /// Returns the current list of configured `Account` records as JSON.
    pub async fn accounts() -> Result<JsonValue, String> {
        let accounts = with_active_app(|app| app.store.accounts())?;
        serde_json::to_value(&accounts).map_err(|err| err.to_string())
    }

    /// Returns the current list of `Mailbox` folders across accounts as JSON.
    pub async fn mailboxes() -> Result<JsonValue, String> {
        let mailboxes = with_active_app(|app| app.store.mailboxes())?;
        serde_json::to_value(&mailboxes).map_err(|err| err.to_string())
    }

    /// Returns the current per-account `AccountSync` states as JSON.
    pub async fn sync_states() -> Result<JsonValue, String> {
        let states = with_active_app(|app| app.store.sync_states())?;
        serde_json::to_value(&states).map_err(|err| err.to_string())
    }

    /// Returns the current outgoing `OutboxItem` queue as JSON.
    pub async fn outbox() -> Result<JsonValue, String> {
        let outbox = with_active_app(|app| app.store.outbox())?;
        serde_json::to_value(&outbox).map_err(|err| err.to_string())
    }

    /// Subscribes to live `fluxmail_proto::Event` broadcasts as JSON objects.
    /// Outbox updates arrive as complete `OutboxChanged` snapshots.
    /// Returns a disposer function (`() => void`) that unsubscribes on call or
    /// automatically when the owning TSX scope cleans up.
    pub fn on_event(#[args(event)] listener: Callback<JsonValue>) -> Result<Stop, String> {
        with_active_app(|app| {
            let id = app.next_js_listener.get();
            app.next_js_listener.set(id.saturating_add(1));
            app.js_listeners.borrow_mut().push((id, listener));
            let list = Rc::clone(&app.js_listeners);
            Stop::new(move || {
                list.borrow_mut().retain(|(entry_id, _)| *entry_id != id);
            })
        })
    }
}

/// Navigation controller exposed to TSX extensions and custom layouts.
#[module]
pub struct FluxMailNav;

#[module]
impl FluxMailNav {
    /// Switches to the mail workspace and selects a unified mailbox
    /// (`"inbox"`, `"drafts"`, `"sent"`, `"archive"`, `"junk"`, `"trash"`).
    pub async fn select_mailbox(mailbox: SharedString) -> Result<(), String> {
        let parsed = Mailbox::from_key(mailbox.as_ref())
            .ok_or_else(|| format!("unknown mailbox '{}'", mailbox.as_ref()))?;
        with_active_app(|app| app.nav.select_mailbox(parsed))
    }

    /// Switches to the mail workspace and selects a concrete folder by ID.
    pub async fn select_folder(folder_id: i64) -> Result<(), String> {
        if folder_id <= 0 {
            return Err(format!("folder_id must be positive, got {folder_id}"));
        }
        with_active_app(|app| app.nav.select_folder(MailboxId::new(folder_id)))
    }

    /// Opens a new message composer tab (desktop) or modal (mobile), optionally
    /// pre-filling the `To` address.
    pub async fn open_compose(to: Option<SharedString>) -> Result<(), String> {
        let req = match to {
            Some(addr) if !addr.trim().is_empty() => ComposeRequest::NewTo(addr.to_string()),
            _ => ComposeRequest::New,
        };
        with_active_app(|app| app.nav.open_compose(req))
    }

    /// Opens Settings at a built-in section (such as `"accounts"` or
    /// `"rules"`) or a registered custom settings section ID.
    pub async fn open_settings(section: Option<SharedString>) -> Result<(), String> {
        let target = match section.as_deref().map(str::trim) {
            None | Some("") | Some("accounts") => SettingsSection::Accounts,
            Some("general") => SettingsSection::General,
            Some("rules") => SettingsSection::Rules,
            Some("appearance") => SettingsSection::Appearance,
            Some("notifications") => SettingsSection::Notifications,
            Some("translation") => SettingsSection::Translation,
            Some("triage") => SettingsSection::Triage,
            Some("security") => SettingsSection::Security,
            Some("network") => SettingsSection::Network,
            Some("data") => SettingsSection::Data,
            Some("cloud") => SettingsSection::Cloud,
            Some(ext) => SettingsSection::Extension(ExtensionId::new(ext)),
        };
        with_active_app(|app| app.nav.open_settings(target))
    }

    /// Shows the attachment center in the workbench or over the mobile sidebar.
    pub async fn open_attachments() -> Result<(), String> {
        with_active_app(|app| app.nav.activate(Tab::Attachments))
    }

    /// Activates a registered custom workspace place by extension ID.
    pub async fn activate_workspace(id: SharedString) -> Result<(), String> {
        let ext_id = ExtensionId::new(id.as_ref());
        with_active_app(|app| app.nav.activate(Tab::Extension(ext_id)))
    }

    /// Opens the Add Account dialog.
    pub async fn open_add_account() -> Result<(), String> {
        with_active_app(|app| app.nav.open_add_account(AddStep::Choose))
    }

    /// Opens the `Cmd+K` Command Palette.
    pub async fn open_palette() -> Result<(), String> {
        with_active_app(|app| app.nav.open_palette())
    }
}

/// Appearance & language preferences controller exposed to TSX extensions.
#[module]
pub struct FluxMailPrefs;

#[module]
impl FluxMailPrefs {
    /// Updates the theme mode (`"system"`, `"light"`, or `"dark"`).
    pub async fn set_theme_mode(mode: SharedString) -> Result<(), String> {
        let parsed = match mode.trim().to_ascii_lowercase().as_str() {
            "system" => ThemeMode::System,
            "light" => ThemeMode::Light,
            "dark" => ThemeMode::Dark,
            other => return Err(format!("unknown theme mode '{other}'")),
        };
        with_active_app(|app| app.prefs.set_theme_mode(parsed))
    }

    /// Updates the UI language (`"system"`, `"en"`, or `"zh"`).
    pub async fn set_language(language: SharedString) -> Result<(), String> {
        let parsed = match language.trim().to_ascii_lowercase().as_str() {
            "system" => Language::System,
            "en" | "english" => Language::English,
            "zh" | "zh-cn" | "chinese" => Language::SimplifiedChinese,
            other => return Err(format!("unknown language '{other}'")),
        };
        with_active_app(|app| app.prefs.set_language(parsed))
    }

    /// Returns the active translation provider ID (default `"google_free"`).
    pub async fn translation_provider() -> Result<SharedString, String> {
        with_active_app(|app| SharedString::from(app.prefs.translation().provider))
    }

    /// Sets the active translation provider ID (`"google_free"` or an extension ID).
    pub async fn set_translation_provider(provider: SharedString) -> Result<(), String> {
        with_active_app(|app| app.prefs.set_translation_provider(provider.to_string()))
    }

    /// Returns the active default translation target language tag (`"auto"`, `"zh-CN"`, `"en"`, …).
    pub async fn translation_target() -> Result<SharedString, String> {
        with_active_app(|app| SharedString::from(app.prefs.translation().target.tag()))
    }

    /// Updates the default translation target language (`"auto"`, `"zh-CN"`, `"en"`, …).
    pub async fn set_translation_target(target: SharedString) -> Result<(), String> {
        let parsed = TranslationTarget::from_tag(target.as_ref())
            .ok_or_else(|| format!("unknown translation target '{}'", target.as_ref()))?;
        with_active_app(|app| app.prefs.set_translation_target(parsed))
    }
}

/// Runtime introspection host for active UI extensions, surfaces, workspaces,
/// settings sections, and commands.
#[module]
pub struct ExtensionHost;

#[module]
impl ExtensionHost {
    /// Host extension API version for `.nshpkg` hot-update compatibility checks.
    pub fn api_version() -> u32 {
        2
    }

    /// Lists actively overridden surface keys.
    pub async fn overridden_surfaces() -> Result<Vec<SharedString>, String> {
        with_active_app(|app| {
            app.extensions
                .overridden_surfaces()
                .into_iter()
                .map(|s| SharedString::from(s.key()))
                .collect()
        })
    }

    /// Lists registered workspace place extension IDs in display order.
    pub async fn list_workspaces() -> Result<Vec<SharedString>, String> {
        with_active_app(|app| {
            app.extensions
                .workspaces()
                .into_iter()
                .map(|ws| ws.id.as_str())
                .collect()
        })
    }

    /// Lists registered settings section extension IDs in display order.
    pub async fn list_settings_sections() -> Result<Vec<SharedString>, String> {
        with_active_app(|app| {
            app.extensions
                .settings_sections()
                .into_iter()
                .map(|s| s.id.as_str())
                .collect()
        })
    }

    /// Lists registered command extension IDs in display order.
    pub async fn list_commands() -> Result<Vec<SharedString>, String> {
        with_active_app(|app| {
            app.extensions
                .commands()
                .into_iter()
                .map(|c| c.id.as_str())
                .collect()
        })
    }

    /// Lists registered dynamic translation provider IDs in display order.
    pub async fn list_translators() -> Result<Vec<SharedString>, String> {
        with_active_app(|app| {
            app.extensions
                .translators()
                .into_iter()
                .map(|t| t.id.as_str())
                .collect()
        })
    }

    /// Lists registered attachment security inspector IDs in execution order.
    pub async fn list_security_inspectors() -> Result<Vec<SharedString>, String> {
        with_active_app(|app| {
            app.extensions
                .security_inspectors()
                .into_iter()
                .map(|i| i.id.as_str())
                .collect()
        })
    }

    /// Lists registered custom attachment viewer IDs in priority order.
    pub async fn list_attachment_viewers() -> Result<Vec<SharedString>, String> {
        with_active_app(|app| {
            app.extensions
                .attachment_viewers()
                .into_iter()
                .map(|v| v.id.as_str())
                .collect()
        })
    }

    /// Completes an in-flight [`AttachmentSecurityInspectorExt`] scan with a
    /// serialized `AttachmentSecurityReport` JSON object.
    pub async fn resolve_security_inspection(
        request_id: u64,
        report: JsonValue,
    ) -> Result<(), String> {
        let parsed: fluxmail_proto::AttachmentSecurityReport = serde_json::from_value(report)
            .map_err(|err| format!("invalid AttachmentSecurityReport JSON: {err}"))?;
        let sender = PENDING_SECURITY_INSPECTIONS.with(|map| map.borrow_mut().remove(&request_id));
        if let Some(tx) = sender {
            tx.try_send(Ok(parsed)).ok();
        }
        Ok(())
    }

    /// Fails an in-flight [`AttachmentSecurityInspectorExt`] scan.
    pub async fn reject_security_inspection(
        request_id: u64,
        message: SharedString,
    ) -> Result<(), String> {
        let sender = PENDING_SECURITY_INSPECTIONS.with(|map| map.borrow_mut().remove(&request_id));
        if let Some(tx) = sender {
            tx.try_send(Err(message.to_string())).ok();
        }
        Ok(())
    }

    /// Completes an in-flight [`TranslatorProviderExt`] request with `{ detectedSource?, translations }`.
    pub async fn resolve_translation(request_id: u64, result: JsonValue) -> Result<(), String> {
        let detected_source = result
            .get("detectedSource")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let translations = result
            .get("translations")
            .and_then(serde_json::Value::as_array)
            .ok_or_else(|| "result.translations must be an array of strings".to_owned())?
            .iter()
            .map(|item| {
                item.as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| "each entry in result.translations must be a string".to_owned())
            })
            .collect::<Result<Vec<String>, String>>()?;
        let sender = PENDING_TRANSLATIONS.with(|map| map.borrow_mut().remove(&request_id));
        if let Some(tx) = sender {
            tx.try_send(Ok(TranslationOutcome {
                detected_source,
                translations,
            }))
            .ok();
        }
        Ok(())
    }

    /// Fails an in-flight [`TranslatorProviderExt`] request with a user-visible message.
    pub async fn reject_translation(request_id: u64, message: SharedString) -> Result<(), String> {
        let sender = PENDING_TRANSLATIONS.with(|map| map.borrow_mut().remove(&request_id));
        if let Some(tx) = sender {
            tx.try_send(Err(message.to_string())).ok();
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::task::{Context, Waker};

    use super::*;

    #[test]
    fn a_request_ends_when_its_component_unmounts() {
        let (unmount, mounted) = async_channel::bounded(1);
        let mut cx = Context::from_waker(Waker::noop());
        let asked = Cell::new(0);
        let ask = || {
            ask_component(
                &PENDING_TRANSLATIONS,
                &NEXT_TRANSLATION_REQUEST_ID,
                mounted.clone(),
                |_| asked.set(asked.get() + 1),
            )
        };

        let mut request = pin!(ask());
        assert!(request.as_mut().poll(&mut cx).is_pending());
        assert_eq!(asked.get(), 1);
        unmount.close();
        assert!(matches!(request.as_mut().poll(&mut cx), Poll::Ready(None)));
        assert!(PENDING_TRANSLATIONS.with_borrow(|map| map.is_empty()));

        // Whoever still holds the registration gets an answer at once.
        let mut late = pin!(ask());
        assert!(matches!(late.as_mut().poll(&mut cx), Poll::Ready(None)));
        assert_eq!(asked.get(), 1);
    }
}
