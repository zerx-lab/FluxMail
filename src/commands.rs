//! The app's commands: every action the command palette lists and the
//! keyboard reaches, in one table. A command has a title, a group, an
//! optional shortcut, and what it does; the palette and the shortcuts both
//! read them from here, so a new command is one more entry.

use std::rc::Rc;

use nsh_core::{
    desktop::CloseReason,
    prelude::{SharedString, Signal, Stored, cleanup, is_desktop, signal, stored, untracked},
};

use crate::{
    extensions::{ExtensionId, Extensions},
    nav::{AddStep, ComposeRequest, Mailbox, Nav, SettingsSection, Tab},
    store::{Preferences, Residency, Support, ThemeMode},
    ui::UiLabel,
};

/// What a command does to the message being read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum MessageAction {
    Reply,
    ReplyAll,
    Forward,
    Archive,
    Move,
    Delete,
    ToggleRead,
    ToggleStar,
    Print,
    /// Enlarges the message's body.
    ZoomIn,
    ZoomOut,
    /// Lets the body follow the pane's width again.
    ZoomFit,
}

impl MessageAction {
    const ALL: [Self; 12] = [
        Self::Reply,
        Self::ReplyAll,
        Self::Forward,
        Self::Archive,
        Self::Move,
        Self::Delete,
        Self::ToggleRead,
        Self::ToggleStar,
        Self::Print,
        Self::ZoomIn,
        Self::ZoomOut,
        Self::ZoomFit,
    ];

    /// Its locale key while no message says which way it goes.
    fn label(self) -> &'static str {
        match self {
            Self::Reply => "mail.reader.reply",
            Self::ReplyAll => "mail.reader.reply_all",
            Self::Forward => "mail.reader.forward",
            Self::Archive => "mail.reader.archive",
            Self::Move => "mail.reader.move",
            Self::Delete => "mail.reader.trash",
            Self::ToggleRead => "mail.reader.mark_read",
            Self::ToggleStar => "mail.reader.star",
            Self::Print => "mail.reader.print.action",
            Self::ZoomIn => "mail.reader.zoom_in",
            Self::ZoomOut => "mail.reader.zoom_out",
            Self::ZoomFit => "mail.reader.zoom_fit",
        }
    }

    /// Its key chord (`keymap` notation), which its button's tooltip names.
    pub(crate) fn shortcut(self) -> Option<&'static str> {
        match self {
            Self::Reply => Some("mod+r"),
            Self::ReplyAll => Some("mod+shift+r"),
            Self::Forward => Some("mod+shift+f"),
            Self::Archive => Some("mod+e"),
            Self::Move => None,
            Self::Delete => Some("backspace"),
            Self::ToggleRead => Some("mod+shift+u"),
            Self::ToggleStar => Some("mod+shift+l"),
            Self::Print => Some("mod+p"),
            Self::ZoomIn => Some("mod+plus"),
            Self::ZoomOut => Some("mod+-"),
            Self::ZoomFit => Some("mod+0"),
        }
    }

    /// Whether it changes the message, which its keys never do while the
    /// person types.
    pub(crate) fn changes_message(self) -> bool {
        !matches!(
            self,
            Self::Reply
                | Self::ReplyAll
                | Self::Forward
                | Self::Print
                | Self::ZoomIn
                | Self::ZoomOut
                | Self::ZoomFit
        )
    }

    /// Other chords people know it by.
    pub(crate) fn aliases(self) -> &'static [&'static str] {
        match self {
            Self::Delete => &["delete", "mod+backspace"],
            // `+` typed with Shift.
            Self::ZoomIn => &["mod+shift+plus"],
            _ => &[],
        }
    }
}

/// What a command does to the messages picked in the list, or to the one
/// being read while none are.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum TriageAction {
    Pin,
    Aside,
    Mute,
    Junk,
    /// Blocks the senders.
    Block,
    /// Opens the strangers who wait for a decision.
    Review,
}

impl TriageAction {
    const ALL: [Self; 6] = [
        Self::Pin,
        Self::Aside,
        Self::Mute,
        Self::Junk,
        Self::Block,
        Self::Review,
    ];

    /// Its locale key while no message says which way it goes.
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Pin => "triage.pin",
            Self::Aside => "triage.aside",
            Self::Mute => "triage.mute",
            Self::Junk => "mail.reader.mark_junk",
            Self::Block => "triage.block",
            Self::Review => "triage.screen.review",
        }
    }

    pub(crate) fn shortcut(self) -> Option<&'static str> {
        match self {
            Self::Pin => Some("mod+shift+p"),
            Self::Aside => Some("mod+shift+s"),
            Self::Mute => Some("mod+shift+m"),
            Self::Junk => Some("mod+shift+j"),
            Self::Block => Some("mod+shift+b"),
            Self::Review => None,
        }
    }
}

/// The four destinations in the organizer of the current mail list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum OrganizerSection {
    Tasks,
    Subscriptions,
    Storage,
    Expenses,
}

impl OrganizerSection {
    pub(crate) const ALL: [Self; 4] = [
        Self::Tasks,
        Self::Subscriptions,
        Self::Storage,
        Self::Expenses,
    ];

    fn command_title(self) -> &'static str {
        match self {
            Self::Tasks => "organizer.command.tasks",
            Self::Subscriptions => "organizer.command.subscriptions",
            Self::Storage => "organizer.command.storage",
            Self::Expenses => "organizer.command.expenses",
        }
    }
}

/// A command of the app.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Command {
    /// Writes a new message.
    Compose,
    /// Acts on the message being read.
    Message(MessageAction),
    /// Acts on the messages picked in the list, else the one open.
    Triage(TriageAction),
    /// Puts the focus in the mail list's search field.
    SearchMail,
    AdvancedSearch,
    Organize(OrganizerSection),
    /// Asks the servers of the mail shown for new messages.
    SyncMail,
    /// Shows a mailbox in the mail.
    GoTo(Mailbox),
    /// Opens the calendar's tab.
    Calendar,
    NewEvent,
    /// Opens the contacts' tab.
    Contacts,
    NewContact,
    /// Shows attachments across accounts or in one account.
    Attachments,
    /// Opens a dynamically registered workspace tab/overlay.
    GoToExtension(ExtensionId),
    /// Opens the dialog that adds an account.
    AddAccount,
    /// Opens the settings at a section.
    Settings(SettingsSection),
    /// Looks for a newer version, or restarts as the one that is ready.
    Update,
    /// Shows the app light, dark, or as the system is.
    Theme(ThemeMode),
    /// Closes the pane in focus of the split the tab shows.
    ClosePane,
    /// Closes the tab shown.
    CloseTab,
    /// Closes the main window: hides it to the menu bar or quits, as the
    /// person chose.
    CloseWindow,
    /// Opens the command palette.
    Palette,
    /// Invokes a dynamically registered extension command.
    Extension(ExtensionId),
}

/// A group of the palette, in its order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) enum Group {
    Mail,
    GoTo,
    Accounts,
    Settings,
    Theme,
    View,
    Extensions,
}

impl Group {
    #[cfg(test)]
    pub(crate) const ALL: [Group; 7] = [
        Group::Mail,
        Group::GoTo,
        Group::Accounts,
        Group::Settings,
        Group::Theme,
        Group::View,
        Group::Extensions,
    ];

    /// The locale key of its heading.
    pub(crate) fn label(self) -> &'static str {
        match self {
            Group::Mail => "command.group.mail",
            Group::GoTo => "command.group.go_to",
            Group::Accounts => "command.group.accounts",
            Group::Settings => "command.group.settings",
            Group::Theme => "command.group.theme",
            Group::View => "command.group.view",
            Group::Extensions => "command.group.extensions",
        }
    }
}

/// What the commands act on.
#[derive(Clone, Copy)]
pub(crate) struct Context {
    pub(crate) nav: Nav,
    pub(crate) prefs: Preferences,
    pub(crate) extensions: Extensions,
    /// The main window's owner; `None` in a tree that does not own it.
    pub(crate) residency: Option<Residency>,
    pub(crate) panes: Panes,
    pub(crate) mail: MailTargets,
}

/// A reader the message commands act through.
#[derive(Clone)]
pub(crate) struct MessageTarget {
    /// Whether the person reads in it now (tracked).
    pub(crate) in_front: Rc<dyn Fn() -> bool>,
    /// The locale key naming an action as it applies now; `None` while it
    /// does not (tracked).
    pub(crate) label: Rc<dyn Fn(MessageAction) -> Option<&'static str>>,
    pub(crate) run: Rc<dyn Fn(MessageAction)>,
    pub(crate) triage: TriageTarget,
}

/// How a reader or the list takes the triage commands.
#[derive(Clone)]
pub(crate) struct TriageTarget {
    /// The locale key naming an action as it applies now; `None` while it
    /// does not (tracked).
    pub(crate) label: Rc<dyn Fn(TriageAction) -> Option<&'static str>>,
    pub(crate) run: Rc<dyn Fn(TriageAction)>,
}

/// The mail list the search and sync commands act through.
#[derive(Clone)]
pub(crate) struct ListTarget {
    /// Whether the list shows now (tracked).
    pub(crate) in_front: Rc<dyn Fn() -> bool>,
    pub(crate) search: Rc<dyn Fn()>,
    pub(crate) advanced_search: Rc<dyn Fn()>,
    pub(crate) organize: Rc<dyn Fn(OrganizerSection)>,
    /// Whether a sync can start now (tracked).
    pub(crate) can_sync: Rc<dyn Fn() -> bool>,
    pub(crate) sync: Rc<dyn Fn()>,
    pub(crate) triage: TriageTarget,
}

/// Tells what tracks the targets that one came or went: the stores holding
/// them are not reactive, and the menu bar follows them.
#[derive(Clone, Copy)]
struct Changes(Signal<u32>);

impl Changes {
    fn new() -> Self {
        Self(signal(0))
    }

    fn track(self) {
        let _ = self.0.try_get();
    }

    fn notify(self) {
        untracked(|| {
            if let Some(count) = self.0.try_get() {
                self.0.try_set(count.wrapping_add(1));
            }
        });
    }
}

/// The mail the commands act on. The list and every reader name themselves
/// here while they live, and the one in front takes the command.
#[derive(Clone, Copy)]
pub(crate) struct MailTargets {
    readers: Stored<Vec<(u64, MessageTarget)>>,
    list: Stored<Option<ListTarget>>,
    next: Stored<u64>,
    changes: Changes,
}

impl MailTargets {
    pub(crate) fn new() -> Self {
        Self {
            readers: stored(Vec::new()),
            list: stored(None),
            next: stored(0),
            changes: Changes::new(),
        }
    }

    /// Names a reader for as long as the current owner lives.
    pub(crate) fn add_reader(self, target: MessageTarget) {
        let id = self.next.with(|next| {
            *next = next.wrapping_add(1);
            *next
        });
        self.readers.with(|readers| readers.push((id, target)));
        self.changes.notify();
        cleanup(move || {
            self.readers
                .try_with(|readers| readers.retain(|(known, _)| *known != id));
            self.changes.notify();
        });
    }

    /// Names the list for as long as the current owner lives.
    pub(crate) fn set_list(self, target: ListTarget) {
        self.list.replace(Some(target));
        self.changes.notify();
        cleanup(move || {
            self.list.try_with(|list| *list = None);
            self.changes.notify();
        });
    }

    fn reader(self) -> Option<MessageTarget> {
        self.changes.track();
        self.readers
            .get()
            .into_iter()
            .rev()
            .map(|(_, target)| target)
            .find(|target| (target.in_front)())
    }

    fn list(self) -> Option<ListTarget> {
        self.changes.track();
        self.list.get().filter(|target| (target.in_front)())
    }

    fn label(self, action: MessageAction) -> Option<&'static str> {
        (self.reader()?.label)(action)
    }

    /// What takes `action`: the reader in front, which there is none of
    /// while rows are picked, else the list. The review of strangers is the
    /// list's alone.
    fn triage(self, action: TriageAction) -> Option<TriageTarget> {
        let reader = if action == TriageAction::Review {
            None
        } else {
            self.reader()
        };
        reader
            .map(|reader| reader.triage)
            .or_else(|| self.list().map(|list| list.triage))
    }

    fn triage_label(self, action: TriageAction) -> Option<&'static str> {
        (self.triage(action)?.label)(action)
    }
}

/// The split a page shows, whose pane in focus `⌘W` / `Ctrl+W` closes
/// before the tab or the window: the page names it while it shows.
#[derive(Clone, Copy)]
pub(crate) struct Panes {
    target: Stored<Option<PaneTarget>>,
    changes: Changes,
}

#[derive(Clone)]
struct PaneTarget {
    closable: Rc<dyn Fn() -> bool>,
    close: Rc<dyn Fn()>,
}

impl Panes {
    pub(crate) fn new() -> Self {
        Self {
            target: stored(None),
            changes: Changes::new(),
        }
    }

    /// While the current owner lives, [`Command::ClosePane`] runs `close`
    /// whenever `closable` holds.
    pub(crate) fn target(self, closable: impl Fn() -> bool + 'static, close: impl Fn() + 'static) {
        self.target.replace(Some(PaneTarget {
            closable: Rc::new(closable),
            close: Rc::new(close),
        }));
        self.changes.notify();
        cleanup(move || {
            self.target.try_with(|target| *target = None);
            self.changes.notify();
        });
    }

    fn closable(self) -> bool {
        self.changes.track();
        self.target.get().is_some_and(|target| (target.closable)())
    }

    fn close(self) {
        if let Some(target) = self.target.get() {
            (target.close)();
        }
    }
}

impl Command {
    /// Built-in commands, in the palette's order.
    pub(crate) fn all() -> Vec<Command> {
        let mut all = Command::mail();
        all.extend(Command::places());
        all.push(Command::AddAccount);
        all.extend(SettingsSection::ALL.map(Command::Settings));
        all.push(Command::Update);
        all.extend([ThemeMode::System, ThemeMode::Light, ThemeMode::Dark].map(Command::Theme));
        all.push(Command::ClosePane);
        all.push(Command::CloseTab);
        all.push(Command::CloseWindow);
        all
    }

    fn mail() -> Vec<Command> {
        let mut mail = vec![
            Command::Compose,
            Command::SearchMail,
            Command::AdvancedSearch,
            Command::SyncMail,
        ];
        mail.extend(OrganizerSection::ALL.map(Command::Organize));
        mail.extend(MessageAction::ALL.map(Command::Message));
        mail.extend(TriageAction::ALL.map(Command::Triage));
        mail
    }

    /// The app's own places, and what each of them makes.
    fn places() -> Vec<Command> {
        let mut places = Vec::from(Mailbox::ALL.map(Command::GoTo));
        places.extend([
            Command::Calendar,
            Command::NewEvent,
            Command::Contacts,
            Command::NewContact,
            Command::Attachments,
        ]);
        places
    }

    /// Built-in commands merged with dynamically registered workspaces,
    /// settings sections, and extension commands in group order.
    pub(crate) fn all_with(extensions: Extensions) -> Vec<Command> {
        let dynamic_cmds = extensions.commands();
        let push_custom = |out: &mut Vec<Command>, group: Group| {
            for cmd in &dynamic_cmds {
                if cmd.group == group {
                    out.push(Command::Extension(cmd.id));
                }
            }
        };
        let mut all = Command::mail();
        push_custom(&mut all, Group::Mail);

        all.extend(Command::places());
        for ws in extensions.workspaces() {
            all.push(Command::GoToExtension(ws.id));
        }
        push_custom(&mut all, Group::GoTo);

        all.push(Command::AddAccount);
        push_custom(&mut all, Group::Accounts);

        all.extend(SettingsSection::ALL.map(Command::Settings));
        for sec in extensions.settings_sections() {
            all.push(Command::Settings(SettingsSection::Extension(sec.id)));
        }
        all.push(Command::Update);
        push_custom(&mut all, Group::Settings);

        all.extend([ThemeMode::System, ThemeMode::Light, ThemeMode::Dark].map(Command::Theme));
        push_custom(&mut all, Group::Theme);

        all.push(Command::ClosePane);
        all.push(Command::CloseTab);
        all.push(Command::CloseWindow);
        push_custom(&mut all, Group::View);

        push_custom(&mut all, Group::Extensions);
        all
    }

    /// Built-in locale key for static commands (`None` for dynamic extension entries).
    #[cfg(test)]
    pub(crate) fn builtin_title_key(self) -> Option<&'static str> {
        match self {
            Command::Compose => Some("mail.compose_new"),
            Command::Message(action) => Some(action.label()),
            Command::Triage(action) => Some(action.label()),
            Command::SearchMail => Some("mail.search_label"),
            Command::AdvancedSearch => Some("mail.advanced.title"),
            Command::Organize(section) => Some(section.command_title()),
            Command::SyncMail => Some("mail.refresh"),
            Command::GoTo(mailbox) => Some(mailbox.label()),
            Command::Calendar => Some("calendar.title"),
            Command::NewEvent => Some("calendar.new_event"),
            Command::Contacts => Some("contacts.title"),
            Command::Attachments => Some("attachments.title"),
            Command::NewContact => Some("book.new"),
            Command::AddAccount => Some("accounts.add"),
            Command::Settings(section) => section.builtin_label(),
            Command::Update => Some("update.check"),
            Command::Theme(ThemeMode::System) => Some("appearance.mode.system"),
            Command::Theme(ThemeMode::Light) => Some("appearance.mode.light"),
            Command::Theme(ThemeMode::Dark) => Some("appearance.mode.dark"),
            Command::ClosePane => Some("command.close_pane"),
            Command::CloseTab => Some("command.close_tab"),
            Command::CloseWindow => Some("command.close_window"),
            Command::Palette => Some("command.palette"),
            Command::GoToExtension(_) | Command::Extension(_) => None,
        }
    }

    /// Resolves the display label for both built-in and dynamic commands: a
    /// message's command says what it does to the message in front.
    pub(crate) fn title_label(self, cx: Context) -> UiLabel {
        let extensions = cx.extensions;
        match self {
            Command::Compose => UiLabel::Key("mail.compose_new"),
            Command::Message(action) => {
                UiLabel::Key(cx.mail.label(action).unwrap_or_else(|| action.label()))
            }
            Command::Triage(action) => UiLabel::Key(
                cx.mail
                    .triage_label(action)
                    .unwrap_or_else(|| action.label()),
            ),
            Command::SearchMail => UiLabel::Key("mail.search_label"),
            Command::AdvancedSearch => UiLabel::Key("mail.advanced.title"),
            Command::Organize(section) => UiLabel::Key(section.command_title()),
            Command::SyncMail => UiLabel::Key("mail.refresh"),
            Command::GoTo(mailbox) => UiLabel::Key(mailbox.label()),
            Command::Calendar if !is_desktop() => UiLabel::Key("calendar.open_local"),
            Command::Calendar => UiLabel::Key("calendar.title"),
            Command::NewEvent => UiLabel::Key("calendar.new_event"),
            Command::Contacts => UiLabel::Key("contacts.title"),
            Command::Attachments => UiLabel::Key("attachments.title"),
            Command::NewContact => UiLabel::Key("book.new"),
            Command::GoToExtension(id) => extensions
                .workspace(id)
                .map_or_else(|| UiLabel::Text(id.as_str()), |ws| ws.label),
            Command::AddAccount => UiLabel::Key("accounts.add"),
            Command::Settings(section) => section.title(extensions),
            Command::Update => {
                let ready = cx
                    .residency
                    .and_then(Residency::updates)
                    .is_some_and(|updates| updates.ready().is_some());
                UiLabel::Key(if ready {
                    "update.restart"
                } else {
                    "update.check"
                })
            }
            Command::Theme(ThemeMode::System) => UiLabel::Key("appearance.mode.system"),
            Command::Theme(ThemeMode::Light) => UiLabel::Key("appearance.mode.light"),
            Command::Theme(ThemeMode::Dark) => UiLabel::Key("appearance.mode.dark"),
            Command::ClosePane => UiLabel::Key("command.close_pane"),
            Command::CloseTab => UiLabel::Key("command.close_tab"),
            Command::CloseWindow => UiLabel::Key("command.close_window"),
            Command::Palette => UiLabel::Key("command.palette"),
            Command::Extension(id) => extensions
                .command_untracked(id)
                .map_or_else(|| UiLabel::Text(id.as_str()), |cmd| cmd.title),
        }
    }

    pub(crate) fn group(self, extensions: Extensions) -> Group {
        match self {
            Command::Compose
            | Command::Message(_)
            | Command::Triage(_)
            | Command::SearchMail
            | Command::AdvancedSearch
            | Command::Organize(_)
            | Command::SyncMail => Group::Mail,
            Command::GoTo(_)
            | Command::Calendar
            | Command::NewEvent
            | Command::Contacts
            | Command::Attachments
            | Command::NewContact
            | Command::GoToExtension(_) => Group::GoTo,
            Command::AddAccount => Group::Accounts,
            Command::Settings(_) | Command::Update => Group::Settings,
            Command::Theme(_) => Group::Theme,
            Command::ClosePane | Command::CloseTab | Command::CloseWindow | Command::Palette => {
                Group::View
            }
            Command::Extension(id) => extensions
                .command_untracked(id)
                .map_or(Group::Extensions, |cmd| cmd.group),
        }
    }

    /// Built-in static key chord (`keymap` notation), on the desktops.
    pub(crate) fn builtin_shortcut(self) -> Option<&'static str> {
        match self {
            Command::Compose => Some("mod+n"),
            Command::Message(action) => action.shortcut(),
            Command::Triage(action) => action.shortcut(),
            Command::SearchMail => Some("mod+f"),
            Command::SyncMail => Some("mod+shift+n"),
            Command::Settings(SettingsSection::Accounts) => Some("mod+,"),
            Command::CloseTab => Some("mod+w"),
            Command::CloseWindow => Some("mod+shift+w"),
            Command::Palette => Some("mod+k"),
            _ => None,
        }
    }

    /// Key chord including dynamically registered command shortcuts.
    pub(crate) fn shortcut(self, extensions: Extensions) -> Option<SharedString> {
        if let Some(chord) = self.builtin_shortcut() {
            return Some(SharedString::from(chord));
        }
        if let Command::Extension(id) = self {
            return extensions
                .command_untracked(id)
                .and_then(|cmd| cmd.shortcut);
        }
        None
    }

    /// Whether its keys are left to a text field that has the focus: typing
    /// is about the text, never about the message behind it.
    pub(crate) fn skips_typing(self) -> bool {
        matches!(self, Command::Message(action) if action.changes_message())
            || matches!(self, Command::Triage(_))
    }

    /// Whether it acts on the page under an open dialog, which then keeps
    /// the keyboard to itself.
    pub(crate) fn acts_on_page(self) -> bool {
        matches!(
            self,
            Command::Message(_)
                | Command::Triage(_)
                | Command::SearchMail
                | Command::AdvancedSearch
                | Command::Organize(_)
                | Command::SyncMail
        )
    }

    /// Whether the command exists on this target at all, whatever is shown:
    /// closing a pane, a tab or the window belongs to the desktops.
    pub(crate) fn available_on_target(self) -> bool {
        match self {
            Command::Update | Command::ClosePane | Command::CloseTab | Command::CloseWindow => {
                is_desktop()
            }
            _ => true,
        }
    }

    /// Whether it does something now: closing needs a closable tab shown,
    /// or the main window's owner.
    pub(crate) fn available(self, cx: Context) -> bool {
        // The palette opens over dialogs too, where the page under them is
        // out of reach. It is a dialog itself, which does not count.
        if self.acts_on_page() {
            let palette = usize::from(cx.nav.palette_open());
            if cx.nav.dialog_over_page()
                || crate::store::try_use_store()
                    .is_some_and(|store| store.notifications().open_dialogs() > palette)
            {
                return false;
            }
        }
        match self {
            // Phones and tablets have neither tabs nor a window of the app's.
            Command::ClosePane => is_desktop() && cx.panes.closable(),
            Command::CloseTab => is_desktop() && cx.nav.active().closable_with(cx.extensions),
            Command::CloseWindow => is_desktop() && cx.residency.is_some(),
            Command::Update => cx
                .residency
                .and_then(Residency::updates)
                .is_some_and(|updates| updates.support() != Support::None),
            Command::GoTo(_) => {
                crate::store::try_use_store().is_some_and(|store| store.has_accounts())
            }
            Command::Compose => {
                crate::store::try_use_store().is_some_and(|store| store.has_sending_account())
            }
            Command::Message(action) => cx.mail.label(action).is_some(),
            Command::Triage(action) => cx.mail.triage_label(action).is_some(),
            Command::SearchMail | Command::AdvancedSearch | Command::Organize(_) => {
                cx.mail.list().is_some()
            }
            Command::SyncMail => cx.mail.list().is_some_and(|list| (list.can_sync)()),
            Command::Settings(section) => section.is_available(),
            Command::Extension(id) => cx
                .extensions
                .command_untracked(id)
                .is_some_and(|cmd| (cmd.available)()),
            _ => true,
        }
    }

    /// What its shortcut runs now: the first available of what goes
    /// before it, itself, and what it falls back to. `⌘W` / `Ctrl+W`
    /// closes a pane of the split shown first, then the tab, and the
    /// window when neither can close, as an editor's does. Under a dialog or
    /// the palette it closes nothing: what it would close is out of reach.
    pub(crate) fn for_shortcut(self, cx: Context) -> Option<Command> {
        if self == Command::CloseTab
            && (cx.nav.modal_owns_keyboard()
                || crate::store::try_use_store()
                    .is_some_and(|store| store.notifications().open_dialogs() > 0))
        {
            return None;
        }
        let (before, fallback) = match self {
            Command::CloseTab => (Some(Command::ClosePane), Some(Command::CloseWindow)),
            _ => (None, None),
        };
        before
            .into_iter()
            .chain([self])
            .chain(fallback)
            .find(|command| command.available(cx))
    }

    /// Whether it is the choice of a set that holds now: the theme in use.
    pub(crate) fn checked(self, cx: Context) -> bool {
        match self {
            Command::Theme(mode) => cx.prefs.theme_mode() == mode,
            Command::Extension(id) => cx
                .extensions
                .command_untracked(id)
                .and_then(|cmd| (cmd.checked)())
                .unwrap_or(false),
            _ => false,
        }
    }

    pub(crate) fn run(self, cx: Context) {
        let Context {
            nav,
            prefs,
            extensions,
            residency,
            panes,
            mail,
        } = cx;
        match self {
            Command::Compose => nav.open_compose(ComposeRequest::New),
            Command::Message(action) => {
                if let Some(reader) = mail.reader() {
                    (reader.run)(action);
                }
            }
            Command::Triage(action) => {
                if let Some(target) = mail.triage(action) {
                    (target.run)(action);
                }
            }
            Command::SearchMail => {
                if let Some(list) = mail.list() {
                    (list.search)();
                }
            }
            Command::AdvancedSearch => {
                if let Some(list) = mail.list() {
                    (list.advanced_search)();
                }
            }
            Command::Organize(section) => {
                if let Some(list) = mail.list() {
                    (list.organize)(section);
                }
            }
            Command::SyncMail => {
                if let Some(list) = mail.list() {
                    (list.sync)();
                }
            }
            Command::GoTo(mailbox) => nav.select_mailbox(mailbox),
            Command::Calendar => crate::pages::open_calendar(nav, |_| {}),
            Command::NewEvent => crate::pages::open_calendar(nav, |planner| planner.create()),
            Command::Contacts => crate::pages::open_contacts(nav, |_| {}),
            Command::Attachments => nav.activate(Tab::Attachments),
            Command::NewContact => crate::pages::open_contacts(nav, |book| book.create()),
            Command::GoToExtension(id) => nav.activate(Tab::Extension(id)),
            Command::AddAccount => nav.open_add_account(AddStep::Choose),
            Command::Settings(section) => nav.open_settings(section),
            Command::Update => {
                if let Some(residency) = residency {
                    residency.update();
                }
            }
            Command::Theme(mode) => prefs.set_theme_mode(mode),
            Command::ClosePane => panes.close(),
            Command::CloseTab => nav.close(nav.active()),
            Command::CloseWindow => {
                if let Some(residency) = residency {
                    residency.close_main_window(CloseReason::Shortcut);
                }
            }
            Command::Palette => nav.open_palette(),
            Command::Extension(id) => {
                if let Some(cmd) = extensions.command_untracked(id) {
                    (cmd.action)();
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{HashMap, HashSet};

    use super::*;

    #[test]
    fn every_command_and_group_text_is_translated() {
        let english: HashMap<String, String> =
            serde_json::from_str(include_str!("../locales/en.json")).unwrap();
        for group in Group::ALL {
            assert!(english.contains_key(group.label()), "{group:?}");
        }
        for command in Command::all().into_iter().chain([Command::Palette]) {
            assert!(
                english.contains_key(command.builtin_title_key().unwrap()),
                "{command:?}"
            );
        }
    }

    /// One chord runs one command: a second binding would shadow the first.
    #[test]
    fn no_two_commands_share_a_shortcut() {
        let mut seen = HashSet::new();
        for command in Command::all().into_iter().chain([Command::Palette]) {
            let aliases = match command {
                Command::Message(action) => action.aliases(),
                _ => &[],
            };
            for chord in command.builtin_shortcut().iter().chain(aliases) {
                assert!(seen.insert(*chord), "{chord} twice");
            }
        }
    }

    /// The palette lists its commands group by group, as its headings say.
    #[test]
    fn the_palette_order_keeps_each_group_together() {
        let groups: Vec<Group> = Command::all()
            .into_iter()
            .map(|cmd| match cmd {
                Command::Compose
                | Command::Message(_)
                | Command::Triage(_)
                | Command::SearchMail
                | Command::AdvancedSearch
                | Command::Organize(_)
                | Command::SyncMail => Group::Mail,
                Command::GoTo(_)
                | Command::Calendar
                | Command::NewEvent
                | Command::Contacts
                | Command::Attachments
                | Command::NewContact
                | Command::GoToExtension(_) => Group::GoTo,
                Command::AddAccount => Group::Accounts,
                Command::Settings(_) | Command::Update => Group::Settings,
                Command::Theme(_) => Group::Theme,
                Command::ClosePane
                | Command::CloseTab
                | Command::CloseWindow
                | Command::Palette => Group::View,
                Command::Extension(_) => Group::Extensions,
            })
            .collect();
        let mut sorted = groups.clone();
        sorted.sort();
        assert_eq!(groups, sorted);
    }
}
