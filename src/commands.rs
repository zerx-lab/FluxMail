//! The app's commands: every action the command palette lists and the
//! keyboard reaches, in one table. A command has a title, a group, an
//! optional shortcut, and what it does; the palette and the shortcuts both
//! read them from here, so a new command is one more entry.

use std::rc::Rc;

use nsh_core::{
    desktop::CloseReason,
    prelude::{SharedString, Stored, cleanup, is_desktop, stored},
};

use crate::{
    extensions::{ExtensionId, Extensions},
    nav::{AddStep, Mailbox, Nav, SettingsSection, Tab},
    store::{Preferences, Residency, ThemeMode},
    ui::UiLabel,
};

/// A command of the app.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Command {
    /// Shows a mailbox in the mail.
    GoTo(Mailbox),
    /// Opens the contacts' tab.
    Contacts,
    NewContact,
    /// Opens a dynamically registered workspace tab/overlay.
    GoToExtension(ExtensionId),
    /// Opens the dialog that adds an account.
    AddAccount,
    /// Opens the settings at a section.
    Settings(SettingsSection),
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
    GoTo,
    Accounts,
    Settings,
    Theme,
    View,
    Extensions,
}

impl Group {
    #[cfg(test)]
    pub(crate) const ALL: [Group; 6] = [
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
}

/// The split a page shows, whose pane in focus `⌘W` / `Ctrl+W` closes
/// before the tab or the window: the page names it while it shows.
#[derive(Clone, Copy)]
pub(crate) struct Panes(Stored<Option<PaneTarget>>);

#[derive(Clone)]
struct PaneTarget {
    closable: Rc<dyn Fn() -> bool>,
    close: Rc<dyn Fn()>,
}

impl Panes {
    pub(crate) fn new() -> Self {
        Self(stored(None))
    }

    /// While the current owner lives, [`Command::ClosePane`] runs `close`
    /// whenever `closable` holds.
    pub(crate) fn target(self, closable: impl Fn() -> bool + 'static, close: impl Fn() + 'static) {
        self.0.replace(Some(PaneTarget {
            closable: Rc::new(closable),
            close: Rc::new(close),
        }));
        cleanup(move || {
            self.0.try_with(|target| *target = None);
        });
    }

    fn closable(self) -> bool {
        self.0.get().is_some_and(|target| (target.closable)())
    }

    fn close(self) {
        if let Some(target) = self.0.get() {
            (target.close)();
        }
    }
}

impl Command {
    /// Built-in commands, in the palette's order.
    pub(crate) fn all() -> Vec<Command> {
        let mut all: Vec<Command> = Mailbox::ALL.into_iter().map(Command::GoTo).collect();
        all.extend([Command::Contacts, Command::NewContact]);
        all.push(Command::AddAccount);
        all.extend(SettingsSection::ALL.map(Command::Settings));
        all.extend([ThemeMode::System, ThemeMode::Light, ThemeMode::Dark].map(Command::Theme));
        all.push(Command::ClosePane);
        all.push(Command::CloseTab);
        all.push(Command::CloseWindow);
        all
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
        let mut all: Vec<Command> = Mailbox::ALL.into_iter().map(Command::GoTo).collect();
        all.extend([Command::Contacts, Command::NewContact]);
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
            Command::GoTo(mailbox) => Some(mailbox.label()),
            Command::Contacts => Some("contacts.title"),
            Command::NewContact => Some("book.new"),
            Command::AddAccount => Some("accounts.add"),
            Command::Settings(section) => section.builtin_label(),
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

    /// Resolves the display label for both built-in and dynamic commands.
    pub(crate) fn title_label(self, extensions: Extensions) -> UiLabel {
        match self {
            Command::GoTo(mailbox) => UiLabel::Key(mailbox.label()),
            Command::Contacts => UiLabel::Key("contacts.title"),
            Command::NewContact => UiLabel::Key("book.new"),
            Command::GoToExtension(id) => extensions
                .workspace(id)
                .map_or_else(|| UiLabel::Text(id.as_str()), |ws| ws.label),
            Command::AddAccount => UiLabel::Key("accounts.add"),
            Command::Settings(section) => section.title(extensions),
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
            Command::GoTo(_)
            | Command::Contacts
            | Command::NewContact
            | Command::GoToExtension(_) => Group::GoTo,
            Command::AddAccount => Group::Accounts,
            Command::Settings(_) => Group::Settings,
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

    /// Whether the command exists on this target at all, whatever is shown:
    /// closing a pane, a tab or the window belongs to the desktops.
    pub(crate) fn available_on_target(self) -> bool {
        match self {
            Command::ClosePane | Command::CloseTab | Command::CloseWindow => is_desktop(),
            _ => true,
        }
    }

    /// Whether it does something now: closing needs a closable tab shown,
    /// or the main window's owner.
    pub(crate) fn available(self, cx: Context) -> bool {
        match self {
            // Phones and tablets have neither tabs nor a window of the app's.
            Command::ClosePane => is_desktop() && cx.panes.closable(),
            Command::CloseTab => is_desktop() && cx.nav.active().closable_with(cx.extensions),
            Command::CloseWindow => is_desktop() && cx.residency.is_some(),
            Command::GoTo(_) => {
                crate::store::try_use_store().is_some_and(|store| store.has_accounts())
            }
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
    /// window when neither can close, as an editor's does.
    pub(crate) fn for_shortcut(self, cx: Context) -> Option<Command> {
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
        } = cx;
        match self {
            Command::GoTo(mailbox) => nav.select_mailbox(mailbox),
            Command::Contacts => crate::pages::open_contacts(nav),
            Command::NewContact => {
                crate::pages::open_contacts(nav);
                crate::pages::provide_book().create();
            }
            Command::GoToExtension(id) => nav.activate(Tab::Extension(id)),
            Command::AddAccount => nav.open_add_account(AddStep::Choose),
            Command::Settings(section) => nav.open_settings(section),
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
            if let Some(chord) = command.builtin_shortcut() {
                assert!(seen.insert(chord), "{chord} twice");
            }
        }
    }

    /// The palette lists its commands group by group, as its headings say.
    #[test]
    fn the_palette_order_keeps_each_group_together() {
        let groups: Vec<Group> = Command::all()
            .into_iter()
            .map(|cmd| match cmd {
                Command::GoTo(_)
                | Command::Contacts
                | Command::NewContact
                | Command::GoToExtension(_) => Group::GoTo,
                Command::AddAccount => Group::Accounts,
                Command::Settings(_) => Group::Settings,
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
