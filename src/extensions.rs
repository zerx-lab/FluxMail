//! Modular UI extension registry: named slots, hot-swappable surface overrides,
//! dynamic workspace places/tabs, dynamic settings sections, and dynamic
//! commands.
//!
//! Every registration is reactive, isolated behind [`catch_error`], and bound
//! to an [`ExtensionToken`] (or component [`cleanup`]) so hot reloads
//! (`nsh dev`), signed `.nshpkg` updates, and conditional mounts insert or
//! swap UI cleanly without restarting the core mail engine or losing state.

use std::{
    cell::RefCell,
    collections::HashMap,
    rc::Rc,
    sync::{
        LazyLock, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

use nsh_core::prelude::*;

use crate::{
    commands::Group,
    ui::{self, Icon, UiLabel},
};

/// Compact `Copy` identifier for an interned extension, workspace, section, or
/// command name, allowing `Tab` and `SettingsSection` to stay `Copy + Eq + Hash`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ExtensionId(u32);

#[derive(Default)]
struct Interner {
    by_name: HashMap<SharedString, ExtensionId>,
    names: Vec<SharedString>,
}

static INTERNER: LazyLock<Mutex<Interner>> = LazyLock::new(|| Mutex::new(Interner::default()));

impl ExtensionId {
    /// Interns `name` into a stable `Copy` identifier.
    pub fn new(name: impl AsRef<str>) -> Self {
        let raw_name = name.as_ref();
        let mut guard = INTERNER
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(existing) = guard.by_name.get(raw_name).copied() {
            return existing;
        }
        let shared = SharedString::from(raw_name.to_owned());
        let raw = u32::try_from(guard.names.len()).unwrap_or(u32::MAX);
        let id = Self(raw);
        guard.names.push(shared.clone());
        guard.by_name.insert(shared, id);
        id
    }

    /// Alias of [`Self::new`].
    pub fn intern(name: impl AsRef<str>) -> Self {
        Self::new(name)
    }

    /// Returns the interned string name.
    pub fn as_str(self) -> SharedString {
        let guard = INTERNER
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        usize::try_from(self.0)
            .ok()
            .and_then(|index| guard.names.get(index).cloned())
            .unwrap_or_default()
    }
}

/// Canonical named UI slots where plugins and hot-updated TSX bundles can
/// inject controls, banners, panels, or overlays.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, PropEnum)]
pub enum SlotId {
    /// Leading area of the desktop window titlebar before workspace tabs.
    TitlebarStart,
    /// Trailing area of the desktop window titlebar before search & task bell.
    #[default]
    TitlebarEnd,
    /// Utility icons in the desktop activity rail above the theme toggle pill.
    ActivityRailTools,
    /// Full-window overlay layer inside the desktop workbench.
    WorkbenchOverlay,
    /// Action/card slot below the onboarding choices on the Welcome screen.
    WelcomeActions,
    /// Top of the mail sidebar above unified mailboxes.
    SidebarTop,
    /// Bottom of the mail sidebar below account sections.
    SidebarBottom,
    /// Action buttons in the mailbox list header toolbar.
    MailboxActions,
    /// Banner slot between the search field and message list rows.
    MailboxBanner,
    /// Action buttons on the trailing side of the message reader toolbar.
    ReaderActions,
    /// Banner/metadata slot between message envelope and body notices.
    ReaderHeader,
    /// Footer slot below the message reader body.
    ReaderFooter,
    /// Toolbar slot inside the message composer header bar.
    ComposeToolbar,
    /// Footer slot at the bottom of the message composer.
    ComposeFooter,
    /// Header action slot in the Contacts directory pane.
    ContactsHeader,
    /// Additional sections below the Accounts settings list.
    SettingsAccountsAfter,
    /// Additional sections below the Appearance settings controls.
    SettingsAppearanceAfter,
    /// Additional sections below the Notifications settings controls (macOS).
    SettingsNotificationsAfter,
}

impl SlotId {
    /// Stable wire/key name for this slot.
    pub const fn key(self) -> &'static str {
        match self {
            Self::TitlebarStart => "titlebarStart",
            Self::TitlebarEnd => "titlebarEnd",
            Self::ActivityRailTools => "activityRailTools",
            Self::WorkbenchOverlay => "workbenchOverlay",
            Self::WelcomeActions => "welcomeActions",
            Self::SidebarTop => "sidebarTop",
            Self::SidebarBottom => "sidebarBottom",
            Self::MailboxActions => "mailboxActions",
            Self::MailboxBanner => "mailboxBanner",
            Self::ReaderActions => "readerActions",
            Self::ReaderHeader => "readerHeader",
            Self::ReaderFooter => "readerFooter",
            Self::ComposeToolbar => "composeToolbar",
            Self::ComposeFooter => "composeFooter",
            Self::ContactsHeader => "contactsHeader",
            Self::SettingsAccountsAfter => "settingsAccountsAfter",
            Self::SettingsAppearanceAfter => "settingsAppearanceAfter",
            Self::SettingsNotificationsAfter => "settingsNotificationsAfter",
        }
    }
}

/// Canonical named UI surfaces that can be hot-replaced individually via
/// [`Extensions::override_surface`] or `<SurfaceOverride />` while leaving
/// sibling modules and core engine state untouched.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, PropEnum)]
pub enum SurfaceId {
    /// Desktop workbench shell.
    #[default]
    Workbench,
    /// Backend loading / connection error splash surface.
    Status,
    /// Onboarding welcome surface.
    Welcome,
    /// 3-column adaptive mail workspace.
    Mail,
    /// Mailboxes & account folders sidebar column.
    MailSidebar,
    /// Message list, filters, and search column.
    MailList,
    /// Message reader & security inspector column.
    MailReader,
    /// Rich-text / Markdown message composer surface.
    Compose,
    /// Contacts directory surface.
    Contacts,
    /// Settings container surface.
    Settings,
    /// Accounts management settings section.
    SettingsAccounts,
    /// Theme, palette, language, and window glass settings section.
    SettingsAppearance,
    /// macOS incoming mail notification & Dynamic Island settings section.
    SettingsNotifications,
    /// Outbox & background sync task panel.
    Tasks,
    /// Add-account wizard dialog surface.
    AddAccount,
}

impl SurfaceId {
    pub const WORKBENCH: Self = Self::Workbench;
    pub const STATUS: Self = Self::Status;
    pub const WELCOME: Self = Self::Welcome;
    pub const MAIL: Self = Self::Mail;
    pub const MAIL_SIDEBAR: Self = Self::MailSidebar;
    pub const MAIL_LIST: Self = Self::MailList;
    pub const MAIL_READER: Self = Self::MailReader;
    pub const COMPOSE: Self = Self::Compose;
    pub const CONTACTS: Self = Self::Contacts;
    pub const SETTINGS: Self = Self::Settings;
    pub const SETTINGS_ACCOUNTS: Self = Self::SettingsAccounts;
    pub const SETTINGS_APPEARANCE: Self = Self::SettingsAppearance;
    pub const SETTINGS_NOTIFICATIONS: Self = Self::SettingsNotifications;
    pub const TASKS: Self = Self::Tasks;
    pub const ADD_ACCOUNT: Self = Self::AddAccount;

    /// Stable wire/key name for this surface.
    pub const fn key(self) -> &'static str {
        match self {
            Self::Workbench => "workbench",
            Self::Status => "status",
            Self::Welcome => "welcome",
            Self::Mail => "mail",
            Self::MailSidebar => "mailSidebar",
            Self::MailList => "mailList",
            Self::MailReader => "mailReader",
            Self::Compose => "compose",
            Self::Contacts => "contacts",
            Self::Settings => "settings",
            Self::SettingsAccounts => "settingsAccounts",
            Self::SettingsAppearance => "settingsAppearance",
            Self::SettingsNotifications => "settingsNotifications",
            Self::Tasks => "tasks",
            Self::AddAccount => "addAccount",
        }
    }
}

/// Scoped mailbox metadata passed to [`SlotId::MailboxBanner`] renderers.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MailboxContext {
    /// Unified mailbox key (`"inbox"`, `"drafts"`, etc.).
    pub mailbox: SharedString,
    /// Concrete folder ID when viewing a specific account folder.
    pub folder_id: Option<i64>,
    /// Owning account ID when viewing a specific account folder.
    pub account_id: Option<i64>,
}

/// Scoped message metadata passed to [`SlotId::ReaderActions`],
/// [`SlotId::ReaderHeader`], and [`SlotId::ReaderFooter`] renderers.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MessageContext {
    /// Selected message ID.
    pub id: i64,
    /// Owning account ID.
    pub account_id: i64,
    /// Owning folder/mailbox ID.
    pub mailbox_id: i64,
    /// Message subject.
    pub subject: SharedString,
    /// Primary sender email address, if present.
    pub from: Option<SharedString>,
    /// Whether the message is marked seen/read.
    pub seen: bool,
    /// Whether the message is starred/flagged.
    pub flagged: bool,
}

/// Scoped compose session metadata passed to [`SurfaceId::Compose`],
/// [`SlotId::ComposeToolbar`], and [`SlotId::ComposeFooter`] renderers.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ComposeContext {
    /// Compose session identifier.
    pub compose_id: u64,
    /// Selected sender account ID, if resolved.
    pub account_id: Option<i64>,
}

/// Context object passed to every slot, surface override, dynamic workspace, or
/// dynamic settings renderer in Rust and TSX.
#[derive(Debug, Clone, PartialEq, Eq, Default, JsObject)]
pub struct SlotContext {
    /// Target slot, surface, workspace, or settings section identifier.
    pub target: SharedString,
    /// Optional instance scope (e.g. message ID, compose tab ID, folder ID).
    pub scope: Option<SharedString>,
    /// Active mailbox key when rendered inside the mail workspace.
    pub mailbox: Option<SharedString>,
    /// Scoped account ID when rendered for a concrete account/message.
    pub account_id: Option<i64>,
    /// Scoped folder/mailbox ID when viewing a folder or message.
    pub mailbox_id: Option<i64>,
    /// Scoped message ID when rendered inside the reader.
    pub message_id: Option<i64>,
    /// Scoped message subject when rendered inside the reader.
    pub subject: Option<SharedString>,
    /// Scoped sender address when rendered inside the reader.
    pub from: Option<SharedString>,
    /// Scoped compose session ID when rendered inside the composer.
    pub compose_id: Option<u64>,
}

impl SlotContext {
    /// Plain context with only the `target` name set.
    pub fn plain(target: impl Into<SharedString>) -> Self {
        Self {
            target: target.into(),
            ..Self::default()
        }
    }

    /// Builds a [`SlotContext`] from [`MailboxContext`].
    pub fn from_mailbox(target: impl Into<SharedString>, ctx: &MailboxContext) -> Self {
        Self {
            target: target.into(),
            scope: ctx
                .folder_id
                .map(|id| SharedString::from(format!("folder:{id}")))
                .or_else(|| Some(ctx.mailbox.clone())),
            mailbox: Some(ctx.mailbox.clone()),
            account_id: ctx.account_id,
            mailbox_id: ctx.folder_id,
            ..Self::default()
        }
    }

    /// Builds a [`SlotContext`] from [`MessageContext`].
    pub fn from_message(target: impl Into<SharedString>, ctx: &MessageContext) -> Self {
        Self {
            target: target.into(),
            scope: Some(SharedString::from(format!("msg:{}", ctx.id))),
            account_id: Some(ctx.account_id),
            mailbox_id: Some(ctx.mailbox_id),
            message_id: Some(ctx.id),
            subject: Some(ctx.subject.clone()),
            from: ctx.from.clone(),
            ..Self::default()
        }
    }

    /// Builds a [`SlotContext`] from [`ComposeContext`].
    pub fn from_compose(target: impl Into<SharedString>, ctx: &ComposeContext) -> Self {
        Self {
            target: target.into(),
            scope: Some(SharedString::from(format!("compose:{}", ctx.compose_id))),
            account_id: ctx.account_id,
            compose_id: Some(ctx.compose_id),
            ..Self::default()
        }
    }
}

/// Trait converting typed domain contexts into [`SlotContext`].
pub trait IntoSlotContext {
    fn into_slot_context(self, target: &'static str) -> SlotContext;
}

impl IntoSlotContext for SlotContext {
    fn into_slot_context(mut self, target: &'static str) -> SlotContext {
        if self.target.is_empty() {
            self.target = SharedString::from(target);
        }
        self
    }
}

impl IntoSlotContext for MailboxContext {
    fn into_slot_context(self, target: &'static str) -> SlotContext {
        SlotContext::from_mailbox(target, &self)
    }
}

impl IntoSlotContext for MessageContext {
    fn into_slot_context(self, target: &'static str) -> SlotContext {
        SlotContext::from_message(target, &self)
    }
}

impl IntoSlotContext for ComposeContext {
    fn into_slot_context(self, target: &'static str) -> SlotContext {
        SlotContext::from_compose(target, &self)
    }
}

/// Where a dynamic workspace appears on the desktop activity rail.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, PropEnum)]
pub enum ActivityPlacement {
    /// Pinned in the top navigation group alongside Mail and Contacts.
    #[default]
    Top,
    /// Pinned at the bottom above Settings.
    Bottom,
    /// Tab/command-only workspace without a permanent rail icon.
    Hidden,
}

#[derive(Clone)]
struct SlotEntry {
    reg_id: u64,
    id: ExtensionId,
    order: i32,
    renderer: Renderer<SlotContext>,
}

impl PartialEq for SlotEntry {
    fn eq(&self, other: &Self) -> bool {
        self.reg_id == other.reg_id && self.id == other.id && self.order == other.order
    }
}

#[derive(Clone)]
struct SurfaceEntry {
    reg_id: u64,
    id: ExtensionId,
    priority: i32,
    renderer: Renderer<SlotContext>,
}

impl PartialEq for SurfaceEntry {
    fn eq(&self, other: &Self) -> bool {
        self.reg_id == other.reg_id && self.id == other.id && self.priority == other.priority
    }
}

/// Builder / descriptor for a dynamically registered top-level workspace place/tab.
#[derive(Clone)]
pub struct WorkspaceRegistration {
    pub(crate) reg_id: u64,
    pub id: ExtensionId,
    pub label: UiLabel,
    pub icon: Icon,
    pub placement: ActivityPlacement,
    pub closable: bool,
    pub order: i32,
    pub shortcut: Option<SharedString>,
    pub(crate) renderer: Renderer<SlotContext>,
}

impl PartialEq for WorkspaceRegistration {
    fn eq(&self, other: &Self) -> bool {
        self.reg_id == other.reg_id
            && self.id == other.id
            && self.label == other.label
            && self.icon == other.icon
            && self.placement == other.placement
            && self.closable == other.closable
            && self.order == other.order
            && self.shortcut == other.shortcut
    }
}

impl WorkspaceRegistration {
    /// Creates a workspace registration backed by a Rust view closure.
    pub fn new<E: IntoElement>(
        id: ExtensionId,
        label: impl Into<SharedString>,
        icon: Icon,
        view_fn: impl Fn() -> E + 'static,
    ) -> Self {
        Self::with_renderer(
            id,
            label,
            icon,
            Renderer::new(move |_: &SlotContext| view_fn()),
        )
    }

    /// Creates a workspace registration backed by a [`Renderer<SlotContext>`] (TSX or Rust).
    pub fn with_renderer(
        id: ExtensionId,
        label: impl Into<SharedString>,
        icon: Icon,
        renderer: Renderer<SlotContext>,
    ) -> Self {
        Self {
            reg_id: 0,
            id,
            label: UiLabel::Text(label.into()),
            icon,
            placement: ActivityPlacement::Top,
            closable: true,
            order: 0,
            shortcut: None,
            renderer,
        }
    }

    #[must_use]
    pub fn placement(mut self, placement: ActivityPlacement) -> Self {
        self.placement = placement;
        self
    }

    #[must_use]
    pub fn closable(mut self, closable: bool) -> Self {
        self.closable = closable;
        self
    }

    #[must_use]
    pub fn order(mut self, order: i32) -> Self {
        self.order = order;
        self
    }

    #[must_use]
    pub fn shortcut(mut self, shortcut: impl Into<SharedString>) -> Self {
        let s = shortcut.into();
        self.shortcut = (!s.trim().is_empty()).then_some(s);
        self
    }
}

/// Builder / descriptor for a dynamically registered settings section.
#[derive(Clone)]
pub struct SettingsSectionRegistration {
    pub(crate) reg_id: u64,
    pub id: ExtensionId,
    pub label: UiLabel,
    pub icon: Icon,
    pub order: i32,
    pub(crate) renderer: Renderer<SlotContext>,
}

impl PartialEq for SettingsSectionRegistration {
    fn eq(&self, other: &Self) -> bool {
        self.reg_id == other.reg_id
            && self.id == other.id
            && self.label == other.label
            && self.icon == other.icon
            && self.order == other.order
    }
}

impl SettingsSectionRegistration {
    /// Creates a settings section registration backed by a Rust view closure.
    pub fn new<E: IntoElement>(
        id: ExtensionId,
        label: impl Into<SharedString>,
        icon: Icon,
        view_fn: impl Fn() -> E + 'static,
    ) -> Self {
        Self::with_renderer(
            id,
            label,
            icon,
            Renderer::new(move |_: &SlotContext| view_fn()),
        )
    }

    /// Creates a settings section registration backed by a [`Renderer<SlotContext>`].
    pub fn with_renderer(
        id: ExtensionId,
        label: impl Into<SharedString>,
        icon: Icon,
        renderer: Renderer<SlotContext>,
    ) -> Self {
        Self {
            reg_id: 0,
            id,
            label: UiLabel::Text(label.into()),
            icon,
            order: 0,
            renderer,
        }
    }

    #[must_use]
    pub fn order(mut self, order: i32) -> Self {
        self.order = order;
        self
    }
}

/// Builder / descriptor for a dynamically registered command in the Command Palette.
#[derive(Clone)]
pub struct CommandRegistration {
    pub(crate) reg_id: u64,
    pub id: ExtensionId,
    pub title: UiLabel,
    pub(crate) group: Group,
    pub shortcut: Option<SharedString>,
    pub order: i32,
    pub(crate) available: Rc<dyn Fn() -> bool>,
    pub(crate) checked: Rc<dyn Fn() -> Option<bool>>,
    pub(crate) action: Rc<dyn Fn()>,
}

impl PartialEq for CommandRegistration {
    fn eq(&self, other: &Self) -> bool {
        self.reg_id == other.reg_id
            && self.id == other.id
            && self.title == other.title
            && self.group == other.group
            && self.shortcut == other.shortcut
            && self.order == other.order
    }
}

impl CommandRegistration {
    /// Creates a new dynamic command in the Extensions group.
    pub fn new(
        id: ExtensionId,
        title: impl Into<SharedString>,
        action: impl Fn() + 'static,
    ) -> Self {
        Self {
            reg_id: 0,
            id,
            title: UiLabel::Text(title.into()),
            group: Group::Extensions,
            shortcut: None,
            order: 0,
            available: Rc::new(|| true),
            checked: Rc::new(|| None),
            action: Rc::new(action),
        }
    }

    #[must_use]
    pub fn shortcut(mut self, shortcut: impl Into<SharedString>) -> Self {
        let s = shortcut.into();
        self.shortcut = (!s.trim().is_empty()).then_some(s);
        self
    }

    #[must_use]
    pub fn order(mut self, order: i32) -> Self {
        self.order = order;
        self
    }

    #[must_use]
    pub fn available_when(mut self, pred: impl Fn() -> bool + 'static) -> Self {
        self.available = Rc::new(pred);
        self
    }

    #[must_use]
    pub fn checked_when(mut self, pred: impl Fn() -> Option<bool> + 'static) -> Self {
        self.checked = Rc::new(pred);
        self
    }
}

/// RAII handle returned when registering a UI extension. Dropping the token
/// automatically unregisters that exact registration (`reg_id`) and restores
/// any overridden surface; if the same [`ExtensionId`] was already hot-replaced
/// by a newer registration, dropping the old token is a safe no-op.
#[must_use = "dropping an ExtensionToken immediately unregisters the extension"]
pub struct ExtensionToken {
    extensions: Extensions,
    reg_id: u64,
    active: bool,
}

impl ExtensionToken {
    fn new(extensions: Extensions, reg_id: u64) -> Self {
        Self {
            extensions,
            reg_id,
            active: true,
        }
    }

    /// Explicitly unregisters this extension now.
    pub fn unregister(mut self) {
        if self.active {
            self.active = false;
            self.extensions.try_unregister(self.reg_id);
        }
    }

    /// Keeps this registration alive for the lifetime of the [`Extensions`] registry.
    pub fn leak(mut self) {
        self.active = false;
    }
}

impl Drop for ExtensionToken {
    fn drop(&mut self) {
        if self.active {
            self.extensions.try_unregister(self.reg_id);
        }
    }
}

struct RegistryTable {
    next_reg_id: u64,
    slots: HashMap<SlotId, Vec<SlotEntry>>,
    surfaces: HashMap<SurfaceId, Vec<SurfaceEntry>>,
    workspaces: Vec<WorkspaceRegistration>,
    settings: Vec<SettingsSectionRegistration>,
    commands: Vec<CommandRegistration>,
    notify_tx: async_channel::Sender<()>,
}

static NEXT_REGISTRY_ID: AtomicU64 = AtomicU64::new(1);

thread_local! {
    static TABLES: RefCell<HashMap<u64, RegistryTable>> = RefCell::new(HashMap::new());
}

/// Reactive registry of UI slots, surface overrides, workspaces, settings
/// sections, and commands for one application root.
#[derive(Clone, Copy)]
pub struct Extensions {
    registry_id: u64,
    revision: Signal<u64>,
}

/// Returns the ambient [`Extensions`] registry provided at the app root.
#[expect(
    clippy::expect_used,
    reason = "the root component or AppProvider provides Extensions before mounting modules"
)]
pub fn use_extensions() -> Extensions {
    use_context::<Extensions>()
        .or_else(crate::bridge::active_extensions)
        .expect("the root component provides Extensions")
}

/// Returns the ambient [`Extensions`] if mounted inside an app shell, or creates
/// and provides a fresh one when a standalone module is mounted in isolation.
pub fn ensure_extensions() -> Extensions {
    if let Some(existing) = use_context::<Extensions>().or_else(crate::bridge::active_extensions) {
        existing
    } else {
        let created = Extensions::new();
        provide_context(created);
        created
    }
}

impl Default for Extensions {
    fn default() -> Self {
        Self::new()
    }
}

impl Extensions {
    pub fn new() -> Self {
        let registry_id = NEXT_REGISTRY_ID.fetch_add(1, Ordering::Relaxed);
        let revision = signal(0_u64);
        let (notify_tx, notify_rx) = async_channel::bounded::<()>(1);
        TABLES.with(|tables| {
            tables.borrow_mut().insert(
                registry_id,
                RegistryTable {
                    next_reg_id: 1,
                    slots: HashMap::new(),
                    surfaces: HashMap::new(),
                    workspaces: Vec::new(),
                    settings: Vec::new(),
                    commands: Vec::new(),
                    notify_tx,
                },
            );
        });
        spawn(async move {
            while notify_rx.recv().await.is_ok() {
                revision.update(|rev| *rev = rev.wrapping_add(1));
            }
        });
        cleanup(move || {
            TABLES
                .try_with(|tables| {
                    tables.borrow_mut().remove(&registry_id);
                })
                .ok();
        });
        Self {
            registry_id,
            revision,
        }
    }

    fn bump(self) {
        self.revision.update(|rev| *rev = rev.wrapping_add(1));
    }

    fn with_table_mut<R>(self, f: impl FnOnce(&mut RegistryTable) -> R) -> Option<R> {
        TABLES
            .try_with(|tables| {
                let mut map = tables.borrow_mut();
                map.get_mut(&self.registry_id).map(f)
            })
            .ok()
            .flatten()
    }

    fn with_table<R>(self, f: impl FnOnce(&RegistryTable) -> R) -> Option<R> {
        TABLES
            .try_with(|tables| {
                let map = tables.borrow();
                map.get(&self.registry_id).map(f)
            })
            .ok()
            .flatten()
    }

    /// Unregisters `reg_id` safely from any context (including `Drop` during engine teardown).
    pub fn try_unregister(self, reg_id: u64) {
        self.with_table_mut(|table| {
            let mut removed = false;
            for list in table.slots.values_mut() {
                let before = list.len();
                list.retain(|entry| entry.reg_id != reg_id);
                removed |= list.len() != before;
            }
            table.slots.retain(|_, list| !list.is_empty());

            for list in table.surfaces.values_mut() {
                let before = list.len();
                list.retain(|entry| entry.reg_id != reg_id);
                removed |= list.len() != before;
            }
            table.surfaces.retain(|_, list| !list.is_empty());

            let before_ws = table.workspaces.len();
            table.workspaces.retain(|entry| entry.reg_id != reg_id);
            removed |= table.workspaces.len() != before_ws;

            let before_sec = table.settings.len();
            table.settings.retain(|entry| entry.reg_id != reg_id);
            removed |= table.settings.len() != before_sec;

            let before_cmd = table.commands.len();
            table.commands.retain(|entry| entry.reg_id != reg_id);
            removed |= table.commands.len() != before_cmd;

            if removed {
                table.notify_tx.try_send(()).ok();
            }
        });
    }

    /// Registers a Rust closure into `slot` sorted by `(order, reg_id)`.
    /// Re-registering the same `id` inside `slot` hot-replaces the prior entry.
    pub fn register_slot<E: IntoElement>(
        self,
        slot: SlotId,
        id: ExtensionId,
        order: i32,
        view_fn: impl Fn() -> E + 'static,
    ) -> ExtensionToken {
        self.register_slot_renderer(
            slot,
            id,
            order,
            Renderer::new(move |_: &SlotContext| view_fn()),
        )
    }

    /// Registers a [`Renderer<SlotContext>`] (TSX or Rust) into `slot`.
    pub fn register_slot_renderer(
        self,
        slot: SlotId,
        id: ExtensionId,
        order: i32,
        renderer: Renderer<SlotContext>,
    ) -> ExtensionToken {
        let reg_id = self
            .with_table_mut(|table| {
                let reg_id = table.next_reg_id;
                table.next_reg_id = reg_id.wrapping_add(1);
                let list = table.slots.entry(slot).or_default();
                list.retain(|existing| existing.id != id);
                list.push(SlotEntry {
                    reg_id,
                    id,
                    order,
                    renderer,
                });
                list.sort_by(|a, b| a.order.cmp(&b.order).then_with(|| a.reg_id.cmp(&b.reg_id)));
                reg_id
            })
            .unwrap_or(0);
        self.bump();
        ExtensionToken::new(self, reg_id)
    }

    /// Hot-overrides `surface` with a Rust view closure. Higher `priority`
    /// (and newer registration on ties) wins; dropping the token restores the
    /// previous or built-in surface immediately.
    pub fn override_surface<E: IntoElement>(
        self,
        surface: SurfaceId,
        id: ExtensionId,
        priority: i32,
        view_fn: impl Fn() -> E + 'static,
    ) -> ExtensionToken {
        self.override_surface_renderer(
            surface,
            id,
            priority,
            Renderer::new(move |_: &SlotContext| view_fn()),
        )
    }

    /// Hot-overrides `surface` with a [`Renderer<SlotContext>`] (TSX or Rust).
    pub fn override_surface_renderer(
        self,
        surface: SurfaceId,
        id: ExtensionId,
        priority: i32,
        renderer: Renderer<SlotContext>,
    ) -> ExtensionToken {
        let reg_id = self
            .with_table_mut(|table| {
                let reg_id = table.next_reg_id;
                table.next_reg_id = reg_id.wrapping_add(1);
                let list = table.surfaces.entry(surface).or_default();
                list.retain(|existing| existing.id != id);
                list.push(SurfaceEntry {
                    reg_id,
                    id,
                    priority,
                    renderer,
                });
                list.sort_by(|a, b| {
                    a.priority
                        .cmp(&b.priority)
                        .then_with(|| a.reg_id.cmp(&b.reg_id))
                });
                reg_id
            })
            .unwrap_or(0);
        self.bump();
        ExtensionToken::new(self, reg_id)
    }

    /// Registers a dynamic workspace tab/place. Re-registering the same `id`
    /// hot-replaces it in place.
    pub fn register_workspace(self, mut reg: WorkspaceRegistration) -> ExtensionToken {
        let reg_id = self
            .with_table_mut(|table| {
                let reg_id = table.next_reg_id;
                table.next_reg_id = reg_id.wrapping_add(1);
                reg.reg_id = reg_id;
                let id = reg.id;
                table.workspaces.retain(|existing| existing.id != id);
                table.workspaces.push(reg);
                table
                    .workspaces
                    .sort_by(|a, b| a.order.cmp(&b.order).then_with(|| a.reg_id.cmp(&b.reg_id)));
                reg_id
            })
            .unwrap_or(0);
        self.bump();
        ExtensionToken::new(self, reg_id)
    }

    /// Registers a dynamic settings section. Re-registering the same `id`
    /// hot-replaces it in place.
    pub fn register_settings_section(self, mut reg: SettingsSectionRegistration) -> ExtensionToken {
        let reg_id = self
            .with_table_mut(|table| {
                let reg_id = table.next_reg_id;
                table.next_reg_id = reg_id.wrapping_add(1);
                reg.reg_id = reg_id;
                let id = reg.id;
                table.settings.retain(|existing| existing.id != id);
                table.settings.push(reg);
                table
                    .settings
                    .sort_by(|a, b| a.order.cmp(&b.order).then_with(|| a.reg_id.cmp(&b.reg_id)));
                reg_id
            })
            .unwrap_or(0);
        self.bump();
        ExtensionToken::new(self, reg_id)
    }

    /// Registers a dynamic command into the Command Palette.
    pub fn register_command(self, mut reg: CommandRegistration) -> ExtensionToken {
        let reg_id = self
            .with_table_mut(|table| {
                let reg_id = table.next_reg_id;
                table.next_reg_id = reg_id.wrapping_add(1);
                reg.reg_id = reg_id;
                let id = reg.id;
                table.commands.retain(|existing| existing.id != id);
                table.commands.push(reg);
                table
                    .commands
                    .sort_by(|a, b| a.order.cmp(&b.order).then_with(|| a.reg_id.cmp(&b.reg_id)));
                reg_id
            })
            .unwrap_or(0);
        self.bump();
        ExtensionToken::new(self, reg_id)
    }
    /// Renders all contributions registered for `slot` with plain context.
    /// Emits zero nodes when empty so surrounding flex gaps and keyboard focus
    /// order are completely unaffected.
    pub fn render_slot(self, slot: SlotId) -> AnyElement {
        let target = slot.key();
        self.render_slot_with(slot, move || SlotContext::plain(target))
    }

    /// Renders all contributions registered for `slot` with reactive typed context.
    pub fn render_slot_with<C: IntoSlotContext + 'static>(
        self,
        slot: SlotId,
        context: impl Fn() -> C + 'static,
    ) -> AnyElement {
        let target = slot.key();
        let ctx_memo = computed(move || context().into_slot_context(target));
        let entries = move || {
            let _ = self.revision.get();
            self.with_table(|table| table.slots.get(&slot).cloned().unwrap_or_default())
                .unwrap_or_default()
        };
        each(
            entries,
            |entry: &SlotEntry| entry.reg_id,
            move |entry, _| {
                let SlotEntry {
                    reg_id,
                    id,
                    renderer,
                    ..
                } = entry.get_untracked();
                let name = id.as_str();
                let base_key = format!("slot:{reg_id}:{name}");
                isolated(&name, move || {
                    let ctx = ctx_memo.get();
                    let render_key = match &ctx.scope {
                        Some(scope) => SharedString::from(format!("{base_key}:{scope}")),
                        None => SharedString::from(base_key.clone()),
                    };
                    renderer.render(render_key, ctx)
                })
            },
        )
    }

    /// Renders `surface` using the highest-priority active override if one is
    /// registered, or `fallback` otherwise. Switching between override and
    /// fallback happens reactively without remounting parent containers.
    pub fn render_surface<E: IntoElement>(
        self,
        surface: SurfaceId,
        fallback: impl Fn() -> E + 'static,
    ) -> AnyElement {
        let target = surface.key();
        self.render_surface_with(surface, move || SlotContext::plain(target), fallback)
    }

    /// Renders `surface` with reactive typed `context`, falling back to `fallback`.
    pub fn render_surface_with<C: IntoSlotContext + 'static, E: IntoElement>(
        self,
        surface: SurfaceId,
        context: impl Fn() -> C + 'static,
        fallback: impl Fn() -> E + 'static,
    ) -> AnyElement {
        let target = surface.key();
        let active = computed(move || {
            let _ = self.revision.get();
            self.with_table(|table| {
                table
                    .surfaces
                    .get(&surface)
                    .and_then(|stack| stack.last())
                    .cloned()
            })
            .flatten()
        });
        let ctx_memo = computed(move || context().into_slot_context(target));
        let fallback = Rc::new(fallback);
        dynamic(move || match active.get() {
            Some(SurfaceEntry {
                reg_id, renderer, ..
            }) => {
                let key_prefix = format!("surface:{target}:{reg_id}");
                isolated(target, move || {
                    let ctx = ctx_memo.get();
                    let render_key = match &ctx.scope {
                        Some(scope) => SharedString::from(format!("{key_prefix}:{scope}")),
                        None => SharedString::from(key_prefix.clone()),
                    };
                    renderer.render(render_key, ctx)
                })
            }
            None => {
                let fallback = Rc::clone(&fallback);
                untracked(move || fallback().into_element())
            }
        })
    }

    /// Tracked list of actively overridden surface keys.
    pub fn overridden_surfaces(self) -> Vec<SurfaceId> {
        let _ = self.revision.get();
        self.with_table(|table| table.surfaces.keys().copied().collect())
            .unwrap_or_default()
    }

    /// Tracked list of registered dynamic workspaces.
    pub fn workspaces(self) -> Vec<WorkspaceRegistration> {
        let _ = self.revision.get();
        self.with_table(|table| table.workspaces.clone())
            .unwrap_or_default()
    }

    /// Looks up metadata for a dynamic workspace (tracked).
    pub fn workspace(self, id: ExtensionId) -> Option<WorkspaceRegistration> {
        let _ = self.revision.get();
        self.with_table(|table| table.workspaces.iter().find(|w| w.id == id).cloned())
            .flatten()
    }

    /// Whether `id` is closable in the tab strip (untracked; defaults to `true`).
    pub fn workspace_closable(self, id: ExtensionId) -> bool {
        self.with_table(|table| {
            table
                .workspaces
                .iter()
                .find(|w| w.id == id)
                .is_none_or(|w| w.closable)
        })
        .unwrap_or(true)
    }

    /// Renders a dynamic workspace's content isolated inside [`catch_error`], or
    /// `None` if `id` is no longer registered.
    pub fn render_workspace(self, id: ExtensionId) -> Option<AnyElement> {
        let ws = self.workspace(id)?;
        let name = ws.id.as_str();
        let key = SharedString::from(format!("workspace:{}:{name}", ws.reg_id));
        let renderer = ws.renderer;
        let ctx = SlotContext::plain(name.clone());
        Some(isolated(&name, move || {
            renderer.render(key.clone(), ctx.clone())
        }))
    }

    /// Tracked list of registered dynamic settings sections.
    pub fn settings_sections(self) -> Vec<SettingsSectionRegistration> {
        let _ = self.revision.get();
        self.with_table(|table| table.settings.clone())
            .unwrap_or_default()
    }

    /// Looks up metadata for a dynamic settings section (tracked).
    pub fn settings_section(self, id: ExtensionId) -> Option<SettingsSectionRegistration> {
        let _ = self.revision.get();
        self.with_table(|table| table.settings.iter().find(|s| s.id == id).cloned())
            .flatten()
    }

    /// Renders a dynamic settings section isolated inside [`catch_error`].
    pub fn render_settings_section(self, id: ExtensionId) -> AnyElement {
        let entry = computed(move || self.settings_section(id));
        dynamic(move || match entry.get() {
            Some(sec) => {
                let name = sec.id.as_str();
                let key = SharedString::from(format!("settings:{}:{name}", sec.reg_id));
                let renderer = sec.renderer;
                let ctx = SlotContext::plain(name.clone());
                isolated(&name, move || renderer.render(key.clone(), ctx.clone()))
            }
            None => view().into_element(),
        })
    }

    /// Tracked list of registered dynamic commands.
    pub fn commands(self) -> Vec<CommandRegistration> {
        let _ = self.revision.get();
        self.with_table(|table| table.commands.clone())
            .unwrap_or_default()
    }

    /// Looks up a registered dynamic command (untracked).
    pub fn command_untracked(self, id: ExtensionId) -> Option<CommandRegistration> {
        self.with_table(|table| table.commands.iter().find(|c| c.id == id).cloned())
            .flatten()
    }
}

/// Wraps dynamically injected UI in an error boundary so a faulty hot-updated
/// widget never crashes the surrounding mail workbench.
fn isolated<E: IntoElement>(name: &str, view_fn: impl Fn() -> E + 'static) -> AnyElement {
    let label = name.to_owned();
    catch_error(view_fn, move |error, reset| {
        log::warn!("UI extension '{label}' failed: {error}");
        ui::retry_state("extensions.crashed", move || reset.reset())
    })
}
