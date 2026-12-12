//! Where the person is in the app: the workbench's tabs and the one shown
//! (desktops), the mailbox the mail columns show, which of those columns
//! show where the room is compact, the settings' section, and which of the
//! window's overlays are open (adding an account, the command palette).

use std::collections::HashMap;
use std::rc::Rc;

use fluxmail_proto::{MailboxId, MailboxRole, MessageId};
use nsh_base::ColumnVisibility;
use nsh_core::prelude::*;

use crate::{
    extensions::{ExtensionId, Extensions},
    store::{AddMethod, next_compose_id},
    ui::{Icon, UiLabel},
};

/// The entry points for a new composition tab or modal.
#[derive(Clone, PartialEq, Eq)]
pub(crate) enum ComposeRequest {
    New,
    NewTo(String),
    NewToMany(Vec<fluxmail_proto::Correspondent>),
    Reply(MessageId, Option<SharedString>),
    Forward(MessageId),
}

impl ComposeRequest {
    pub(crate) fn fallback_title_key(&self) -> &'static str {
        match self {
            Self::New | Self::NewTo(_) | Self::NewToMany(_) => "compose.new",
            Self::Reply(_, _) => "compose.reply",
            Self::Forward(_) => "compose.forward",
        }
    }
}

/// Lightweight metadata kept for an open desktop compose tab.
/// Stored as plain values inside [`Nav`]'s root-owned signal so switching tabs
/// never leaves disposed child signals behind.
#[derive(Clone, PartialEq)]
pub(crate) struct ComposeTabMeta {
    pub(crate) request: ComposeRequest,
    pub(crate) title: Option<SharedString>,
    pub(crate) dirty: bool,
    pub(crate) busy: bool,
}
/// Where the dialog that adds an account opens: at the choice of how, or
/// at the form of a way already chosen (the welcome's choices).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AddStep {
    Choose,
    Form(AddMethod),
}

/// A mailbox of the sidebar: every account's mail of one kind, together.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub(crate) enum Mailbox {
    #[default]
    Inbox,
    Drafts,
    Sent,
    Archive,
    Trash,
}

impl Mailbox {
    /// The sidebar's order.
    pub(crate) const ALL: [Mailbox; 5] = [
        Mailbox::Inbox,
        Mailbox::Drafts,
        Mailbox::Sent,
        Mailbox::Archive,
        Mailbox::Trash,
    ];

    /// The locale key of its name.
    pub(crate) fn label(self) -> &'static str {
        match self {
            Mailbox::Inbox => "mailbox.inbox",
            Mailbox::Drafts => "mailbox.drafts",
            Mailbox::Sent => "mailbox.sent",
            Mailbox::Archive => "mailbox.archive",
            Mailbox::Trash => "mailbox.trash",
        }
    }

    /// The locale key of what shows up in it, said while it is empty.
    pub(crate) fn empty_hint(self) -> &'static str {
        match self {
            Mailbox::Inbox => "mailbox.inbox.empty",
            Mailbox::Drafts => "mailbox.drafts.empty",
            Mailbox::Sent => "mailbox.sent.empty",
            Mailbox::Archive => "mailbox.archive.empty",
            Mailbox::Trash => "mailbox.trash.empty",
        }
    }

    pub(crate) fn role(self) -> MailboxRole {
        match self {
            Self::Inbox => MailboxRole::Inbox,
            Self::Drafts => MailboxRole::Drafts,
            Self::Sent => MailboxRole::Sent,
            Self::Archive => MailboxRole::Archive,
            Self::Trash => MailboxRole::Trash,
        }
    }

    /// Stable identifier used in slot contexts and TSX navigation helpers.
    pub(crate) fn key(self) -> &'static str {
        match self {
            Self::Inbox => "inbox",
            Self::Drafts => "drafts",
            Self::Sent => "sent",
            Self::Archive => "archive",
            Self::Trash => "trash",
        }
    }

    /// Parses a mailbox key (`"inbox"`, `"drafts"`, `"sent"`, `"archive"`, `"trash"`).
    pub(crate) fn from_key(key: &str) -> Option<Self> {
        match key.trim().to_ascii_lowercase().as_str() {
            "inbox" => Some(Self::Inbox),
            "drafts" | "draft" => Some(Self::Drafts),
            "sent" => Some(Self::Sent),
            "archive" => Some(Self::Archive),
            "trash" => Some(Self::Trash),
            _ => None,
        }
    }

    /// Icon shown for `self` in sidebars and empty-state placeholders.
    pub(crate) fn glyph(self) -> Icon {
        match self {
            Self::Inbox => Icon::Inbox,
            Self::Drafts => Icon::Drafts,
            Self::Sent => Icon::Send,
            Self::Archive => Icon::Archive,
            Self::Trash => Icon::Trash,
        }
    }
}

/// Localized display name for an account folder.
///
/// Maps well-known [`MailboxRole`]s (and common standard English folder names
/// when the server left the role as [`MailboxRole::Other`]) to the active UI
/// locale; custom user folders keep their original path.
pub(crate) fn folder_display_name(folder: &fluxmail_proto::Mailbox) -> String {
    if let Some(key) = role_locale_key(folder.role) {
        return nsh_core::t!(key);
    }
    if folder.path.len() == 1
        && let Some(leaf) = folder.path.first()
        && let Some(key) = standard_name_locale_key(leaf)
    {
        return nsh_core::t!(key);
    }
    folder.path.join(" / ")
}

/// Sort rank for an account's folders in the sidebar: well-known folders first
/// in standard order, followed by custom folders alphabetically.
pub(crate) fn folder_sort_rank(folder: &fluxmail_proto::Mailbox) -> u8 {
    match folder.role {
        MailboxRole::Inbox => 0,
        MailboxRole::Drafts => 1,
        MailboxRole::Sent => 2,
        MailboxRole::Archive => 3,
        MailboxRole::All => 4,
        MailboxRole::Important => 5,
        MailboxRole::Flagged => 6,
        MailboxRole::Snoozed => 7,
        MailboxRole::Scheduled => 8,
        MailboxRole::Memos => 9,
        MailboxRole::Junk => 10,
        MailboxRole::Trash => 11,
        MailboxRole::Other => 12,
    }
}

fn role_locale_key(role: MailboxRole) -> Option<&'static str> {
    match role {
        MailboxRole::Inbox => Some("mailbox.inbox"),
        MailboxRole::Drafts => Some("mailbox.drafts"),
        MailboxRole::Sent => Some("mailbox.sent"),
        MailboxRole::Archive => Some("mailbox.archive"),
        MailboxRole::Junk => Some("mailbox.junk"),
        MailboxRole::Trash => Some("mailbox.trash"),
        MailboxRole::All => Some("mailbox.all"),
        MailboxRole::Important => Some("mailbox.important"),
        MailboxRole::Flagged => Some("mailbox.flagged"),
        MailboxRole::Snoozed => Some("mailbox.snoozed"),
        MailboxRole::Scheduled => Some("mailbox.scheduled"),
        MailboxRole::Memos => Some("mailbox.memos"),
        MailboxRole::Other => None,
    }
}

fn standard_name_locale_key(name: &str) -> Option<&'static str> {
    match name.trim().to_ascii_lowercase().as_str() {
        "inbox" => Some("mailbox.inbox"),
        "draft" | "drafts" => Some("mailbox.drafts"),
        "sent" | "sent messages" | "sent items" | "sent mail" => Some("mailbox.sent"),
        "archive" | "archives" => Some("mailbox.archive"),
        "junk" | "junk e-mail" | "junk mail" | "spam" | "bulk mail" => Some("mailbox.junk"),
        "trash" | "deleted" | "deleted messages" | "deleted items" | "bin" => Some("mailbox.trash"),
        "all mail" | "all" => Some("mailbox.all"),
        "important" => Some("mailbox.important"),
        "starred" | "flagged" => Some("mailbox.flagged"),
        _ => None,
    }
}

/// A section of the settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub(crate) enum SettingsSection {
    #[default]
    Accounts,
    /// The app's lifecycle on the desktops: what closing the window does
    /// and opening at login.
    General,
    Appearance,
    Notifications,
    Translation,
    /// Dynamically registered settings panel (`<SettingsExtension />` or Rust).
    Extension(ExtensionId),
}

impl SettingsSection {
    /// Built-in sections, in their default order.
    pub(crate) const ALL: [SettingsSection; 5] = [
        SettingsSection::Accounts,
        SettingsSection::General,
        SettingsSection::Appearance,
        SettingsSection::Notifications,
        SettingsSection::Translation,
    ];

    /// Whether `self` should be presented on the active platform.
    pub(crate) fn is_available(self) -> bool {
        match self {
            SettingsSection::General => is_desktop(),
            SettingsSection::Notifications => crate::store::macos_mail_alerts_supported(),
            _ => true,
        }
    }

    /// Locale key for built-in sections (`None` for dynamic extension sections).
    pub(crate) fn builtin_label(self) -> Option<&'static str> {
        match self {
            SettingsSection::Accounts => Some("settings.accounts"),
            SettingsSection::General => Some("settings.general"),
            SettingsSection::Appearance => Some("settings.appearance"),
            SettingsSection::Notifications => Some("settings.notifications"),
            SettingsSection::Translation => Some("settings.translation"),
            SettingsSection::Extension(_) => None,
        }
    }

    /// Resolves the display label for built-in or dynamic sections.
    pub(crate) fn title(self, extensions: Extensions) -> UiLabel {
        match self {
            SettingsSection::Accounts => UiLabel::Key("settings.accounts"),
            SettingsSection::General => UiLabel::Key("settings.general"),
            SettingsSection::Appearance => UiLabel::Key("settings.appearance"),
            SettingsSection::Notifications => UiLabel::Key("settings.notifications"),
            SettingsSection::Translation => UiLabel::Key("settings.translation"),
            SettingsSection::Extension(id) => extensions
                .settings_section(id)
                .map_or_else(|| UiLabel::Text(id.as_str()), |sec| sec.label),
        }
    }
}

/// A tab of the workbench (desktops): a long-lived place the person keeps
/// open beside the others. The mail is always open, first; the others open
/// on demand and close again.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Tab {
    Mail,
    Contacts,
    Settings,
    Compose(u64),
    /// Dynamically registered workspace tab (`<WorkspaceExtension />` or Rust).
    Extension(ExtensionId),
}

impl Tab {
    /// Whether the person can close `self` given the registered workspaces.
    pub(crate) fn closable_with(self, extensions: Extensions) -> bool {
        match self {
            Tab::Mail => false,
            Tab::Extension(id) => extensions.workspace_closable(id),
            Tab::Contacts | Tab::Settings | Tab::Compose(_) => true,
        }
    }
}
/// A correspondence overlay page. Lower pages keep their state during a push.
#[derive(Clone, PartialEq, Eq)]
pub(crate) enum CorrespondencePage {
    Results(Rc<[String]>),
    Message(MessageId),
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct CorrespondenceRoute {
    pub(crate) key: u64,
    pub(crate) page: CorrespondencePage,
}

/// A `Copy` handle to where the person is: the root makes it and hands it
/// to the surfaces that read or change it.
#[derive(Clone, Copy)]
pub(crate) struct Nav {
    mailbox: Signal<Mailbox>,
    folder: Signal<Option<MailboxId>>,
    mail_sidebar_open: Signal<bool>,
    columns: Signal<ColumnVisibility>,
    tabs: Signal<Vec<Tab>>,
    active: Signal<Tab>,
    section: Signal<SettingsSection>,
    settings_page: Signal<bool>,
    extension_page: Signal<Option<ExtensionId>>,
    add_account: Signal<Option<AddStep>>,
    palette: Signal<bool>,
    compose_tabs: Signal<HashMap<u64, ComposeTabMeta>>,
    mobile_compose: Signal<Option<ComposeRequest>>,
    pending_message: Signal<Option<MessageId>>,
    correspondence: Signal<Vec<CorrespondenceRoute>>,
    next_correspondence: Stored<u64>,
    confirming_close: Stored<bool>,
}

/// Returns the ambient [`Nav`] or creates and provides one when a standalone
/// UI module is mounted outside the full shell.
pub(crate) fn ensure_nav() -> Nav {
    if let Some(existing) = use_context::<Nav>().or_else(crate::bridge::active_nav) {
        existing
    } else {
        let created = Nav::new();
        provide_context(created);
        created
    }
}

impl Nav {
    pub(crate) fn new() -> Self {
        Self {
            mailbox: signal(Mailbox::default()),
            folder: signal(None),
            mail_sidebar_open: signal(true),
            columns: signal(ColumnVisibility::All),
            tabs: signal(vec![Tab::Mail]),
            active: signal(Tab::Mail),
            section: signal(SettingsSection::default()),
            settings_page: signal(false),
            extension_page: signal(None),
            add_account: signal(None),
            palette: signal(false),
            compose_tabs: signal(HashMap::new()),
            mobile_compose: signal(None),
            pending_message: signal(None),
            correspondence: signal(Vec::new()),
            next_correspondence: stored(0),
            confirming_close: stored(false),
        }
    }
    /// The mailbox shown (tracked).
    pub(crate) fn mailbox(self) -> Mailbox {
        self.mailbox.get()
    }

    pub(crate) fn folder(self) -> Option<MailboxId> {
        self.folder.get()
    }

    pub(crate) fn select_folder(self, folder: MailboxId) {
        batch(|| {
            self.folder.set(Some(folder));
            self.show_message_list();
            self.extension_page.set(None);
            self.active.set(Tab::Mail);
        });
    }
    /// Shows `mailbox`, turning the workbench to the mail. Where one column
    /// shows at a time, its list comes forward in place of the sidebar.
    pub(crate) fn select_mailbox(self, mailbox: Mailbox) {
        batch(|| {
            self.folder.set(None);
            self.mailbox.set(mailbox);
            self.extension_page.set(None);
            self.active.set(Tab::Mail);
            self.show_message_list();
        });
    }

    /// Navigates to `message` (switching to `mailbox` if known, else Inbox) and
    /// schedules it for selection in the mail list.
    pub(crate) fn open_message(self, mailbox: Option<MailboxId>, message: MessageId) {
        batch(|| {
            self.close_correspondence();
            match mailbox {
                Some(folder) => self.folder.set(Some(folder)),
                None => {
                    self.folder.set(None);
                    self.mailbox.set(Mailbox::Inbox);
                }
            }
            self.extension_page.set(None);
            self.active.set(Tab::Mail);
            self.show_message();
            self.pending_message.set(Some(message));
        });
    }

    /// Pushes a page above its launch surface without changing the workbench tab.
    pub(crate) fn open_correspondence(self, page: CorrespondencePage) {
        if self
            .correspondence
            .with_untracked(|routes| routes.last().is_some_and(|route| route.page == page))
        {
            return;
        }
        let key = self.next_correspondence.get();
        self.next_correspondence.replace(key.wrapping_add(1));
        self.correspondence
            .update(|routes| routes.push(CorrespondenceRoute { key, page }));
    }

    pub(crate) fn correspondence_routes(self) -> Vec<CorrespondenceRoute> {
        self.correspondence.get()
    }

    pub(crate) fn current_correspondence(self) -> Option<u64> {
        self.correspondence
            .with(|routes| routes.last().map(|route| route.key))
    }

    pub(crate) fn correspondence_depth(self) -> usize {
        self.correspondence.with(Vec::len)
    }

    pub(crate) fn back_correspondence(self, key: u64) {
        if untracked(|| self.current_correspondence()) == Some(key) {
            self.correspondence.update(|routes| {
                routes.pop();
            });
        }
    }

    pub(crate) fn close_correspondence(self) {
        self.correspondence.set(Vec::new());
    }

    /// Target message requested by a notification or external jump (tracked).
    pub(crate) fn pending_message(self) -> Option<MessageId> {
        self.pending_message.get()
    }

    /// Clears the pending target message once the mail list has selected it.
    pub(crate) fn clear_pending_message(self) {
        self.pending_message.set(None);
    }

    pub(crate) fn show_message_list(self) {
        if horizontal_size_class() == SizeClass::Compact {
            self.columns.set(ColumnVisibility::DoubleColumn);
        }
    }

    pub(crate) fn show_message(self) {
        if horizontal_size_class() == SizeClass::Compact {
            self.columns.set(ColumnVisibility::DetailOnly);
        }
    }

    /// Whether the desktop mail sidebar is expanded (tracked).
    pub(crate) fn mail_sidebar_open(self) -> bool {
        self.mail_sidebar_open.get()
    }

    /// Toggles the desktop sidebar without changing the current mailbox.
    pub(crate) fn toggle_mail_sidebar(self) {
        self.mail_sidebar_open.update(|open| *open = !*open);
    }

    /// Back from a mailbox's list to the sidebar, where one column shows at
    /// a time.
    pub(crate) fn show_mailboxes(self) {
        self.columns.set(ColumnVisibility::All);
    }

    /// Which columns of the mail show (tracked).
    pub(crate) fn columns(self) -> ColumnVisibility {
        self.columns.get()
    }

    /// Follows the platform: the user or the system changed which columns
    /// show (iOS's back from a column, its sidebar button).
    pub(crate) fn set_columns(self, columns: ColumnVisibility) {
        self.columns.set(columns);
    }

    /// The open tabs, in the tab strip's order (tracked).
    pub(crate) fn tabs(self) -> Vec<Tab> {
        self.tabs.get()
    }

    /// The tab shown (tracked).
    pub(crate) fn active(self) -> Tab {
        self.active.get()
    }

    /// Shows `tab`, opening it at the end of the strip if it is closed.
    pub(crate) fn activate(self, tab: Tab) {
        batch(|| {
            if !self.tabs.with(|tabs| tabs.contains(&tab)) {
                self.tabs.update(|tabs| tabs.push(tab));
            }
            self.active.set(tab);
            if !is_desktop()
                && let Tab::Extension(id) = tab
            {
                self.extension_page.set(Some(id));
            }
        });
    }

    /// Closes `tab` (never the mail). Closing a dirty compose tab asks for
    /// confirmation first; closing any other tab switches to its neighbour.
    pub(crate) fn close(self, tab: Tab) {
        if tab == Tab::Mail {
            return;
        }
        if let Tab::Extension(id) = tab
            && let Some(ext) = use_context::<Extensions>()
            && !ext.workspace_closable(id)
        {
            return;
        }
        if let Tab::Compose(id) = tab {
            let (busy, dirty) = self.compose_tabs.with_untracked(|map| {
                map.get(&id)
                    .map(|meta| (meta.busy, meta.dirty))
                    .unwrap_or((false, false))
            });
            if busy || self.confirming_close.get() {
                return;
            }
            if dirty {
                self.confirming_close.replace(true);
                spawn(async move {
                    let discard = crate::ui::confirm_destructive(
                        nsh_core::t!("compose.discard_title"),
                        "compose.discard_hint",
                        "compose.discard",
                    )
                    .await;
                    self.confirming_close.replace(false);
                    if let Ok(true) = discard {
                        self.force_close_compose(id);
                    }
                });
                return;
            }
            self.force_close_compose(id);
            return;
        }
        self.remove_tab(tab);
    }

    /// Immediately closes a compose tab without prompting (e.g. after send).
    pub(crate) fn force_close_compose(self, id: u64) {
        batch(|| {
            self.compose_tabs.update(|map| {
                map.remove(&id);
            });
            self.remove_tab(Tab::Compose(id));
        });
    }

    fn remove_tab(self, tab: Tab) {
        batch(|| {
            let Some(index) = self
                .tabs
                .with(|tabs| tabs.iter().position(|open| *open == tab))
            else {
                return;
            };
            self.tabs.update(|tabs| {
                tabs.remove(index);
            });
            if self.active.get_untracked() == tab {
                let before = self.tabs.with(|tabs| {
                    tabs.get(index.saturating_sub(1))
                        .copied()
                        .unwrap_or(Tab::Mail)
                });
                self.active.set(before);
            }
        });
    }

    /// Opens a compose session: as an independent workbench tab on desktop,
    /// or as a modal sheet on mobile/compact targets.
    pub(crate) fn open_compose(self, request: ComposeRequest) {
        if !is_desktop() {
            // A nested person card or history reader must never replace
            // the single mobile composer (including attachments) underneath.
            if self.mobile_compose.with_untracked(Option::is_some) {
                self.close_correspondence();
                return;
            }
            batch(|| {
                self.close_correspondence();
                self.mobile_compose.set(Some(request));
            });
            return;
        }
        let id = next_compose_id().0;
        let meta = ComposeTabMeta {
            request,
            title: None,
            dirty: false,
            busy: false,
        };
        batch(|| {
            self.close_correspondence();
            self.compose_tabs.update(|map| {
                map.insert(id, meta);
            });
            let tab = Tab::Compose(id);
            self.tabs.update(|tabs| tabs.push(tab));
            self.active.set(tab);
        });
    }

    /// Looks up the metadata for an open desktop compose tab (tracked).
    pub(crate) fn compose_meta(self, id: u64) -> Option<ComposeTabMeta> {
        self.compose_tabs.with(|map| map.get(&id).cloned())
    }

    /// Updates the displayed tab title for an open desktop compose tab.
    pub(crate) fn set_compose_title(self, id: u64, title: Option<SharedString>) {
        self.compose_tabs.update(|map| {
            if let Some(meta) = map.get_mut(&id) {
                meta.title = title;
            }
        });
    }

    /// Updates the dirty flag for an open desktop compose tab.
    pub(crate) fn set_compose_dirty(self, id: u64, dirty: bool) {
        self.compose_tabs.update(|map| {
            if let Some(meta) = map.get_mut(&id) {
                meta.dirty = dirty;
            }
        });
    }

    /// Updates the busy flag for an open desktop compose tab.
    pub(crate) fn set_compose_busy(self, id: u64, busy: bool) {
        self.compose_tabs.update(|map| {
            if let Some(meta) = map.get_mut(&id) {
                meta.busy = busy;
            }
        });
    }

    /// Signal holding the active mobile compose request, if any.
    pub(crate) fn mobile_compose(self) -> Signal<Option<ComposeRequest>> {
        self.mobile_compose
    }
    /// The settings' section (tracked).
    pub(crate) fn settings_section(self) -> SettingsSection {
        self.section.get()
    }

    /// Turns the settings to `section` where they are already open.
    pub(crate) fn select_settings_section(self, section: SettingsSection) {
        self.section.set(section);
    }

    /// Opens the settings at `section`: their tab on the desktops, their
    /// page over the sidebar or the welcome elsewhere.
    pub(crate) fn open_settings(self, section: SettingsSection) {
        batch(|| {
            self.section.set(section);
            if is_desktop() {
                self.activate(Tab::Settings);
            } else {
                self.extension_page.set(None);
                self.settings_page.set(true);
            }
        });
    }

    /// Whether the settings' page is open over the others (phones and
    /// tablets; tracked).
    pub(crate) fn settings_page_open(self) -> bool {
        self.settings_page.get()
    }

    /// Closes the settings' page (phones and tablets).
    pub(crate) fn close_settings_page(self) {
        self.settings_page.set(false);
    }

    /// Active dynamic workspace overlay on phones and tablets (tracked).
    pub(crate) fn extension_page(self) -> Option<ExtensionId> {
        self.extension_page.get()
    }

    /// Closes the dynamic workspace overlay on phones and tablets.
    pub(crate) fn close_extension_page(self) {
        self.extension_page.set(None);
    }

    /// Where the dialog that adds an account opened, while it is open
    /// (tracked).
    pub(crate) fn adding_account(self) -> Option<AddStep> {
        self.add_account.get()
    }

    /// Opens the dialog that adds an account at `step`, over the palette.
    pub(crate) fn open_add_account(self, step: AddStep) {
        batch(|| {
            self.palette.set(false);
            self.add_account.set(Some(step));
        });
    }

    pub(crate) fn close_add_account(self) {
        self.add_account.set(None);
    }

    /// Whether the command palette is open (tracked).
    pub(crate) fn palette_open(self) -> bool {
        self.palette.get()
    }

    pub(crate) fn open_palette(self) {
        self.palette.set(true);
    }

    pub(crate) fn close_palette(self) {
        self.palette.set(false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A key with no text shows itself; the `locales/` files hold the same
    /// keys (`i18n`'s tests), so English is enough to check.
    #[test]
    fn every_mailbox_and_section_text_is_translated() {
        let english: std::collections::HashMap<String, String> =
            serde_json::from_str(include_str!("../locales/en.json")).unwrap();
        for mailbox in Mailbox::ALL {
            assert!(english.contains_key(mailbox.label()), "{mailbox:?}");
            assert!(english.contains_key(mailbox.empty_hint()), "{mailbox:?}");
        }
        for section in SettingsSection::ALL {
            assert!(
                english.contains_key(section.builtin_label().unwrap()),
                "{section:?}"
            );
        }
    }

    #[test]
    fn folder_display_name_maps_roles_and_standard_names() {
        let english: std::collections::HashMap<String, String> =
            serde_json::from_str(include_str!("../locales/en.json")).unwrap();
        for role in [
            MailboxRole::Inbox,
            MailboxRole::Drafts,
            MailboxRole::Sent,
            MailboxRole::Archive,
            MailboxRole::Junk,
            MailboxRole::Trash,
            MailboxRole::All,
            MailboxRole::Important,
            MailboxRole::Flagged,
            MailboxRole::Snoozed,
            MailboxRole::Scheduled,
            MailboxRole::Memos,
        ] {
            let key = role_locale_key(role).expect("role should map to locale key");
            assert!(english.contains_key(key), "missing key {key}");
        }
        assert_eq!(standard_name_locale_key("INBOX"), Some("mailbox.inbox"));
        assert_eq!(standard_name_locale_key("All Mail"), Some("mailbox.all"));
        assert_eq!(
            standard_name_locale_key("Deleted Messages"),
            Some("mailbox.trash")
        );
        assert_eq!(
            standard_name_locale_key("Sent Messages"),
            Some("mailbox.sent")
        );
        assert_eq!(standard_name_locale_key("SPAM"), Some("mailbox.junk"));
        assert_eq!(standard_name_locale_key("DRAFT"), Some("mailbox.drafts"));
        assert_eq!(standard_name_locale_key("Work"), None);
    }
}
