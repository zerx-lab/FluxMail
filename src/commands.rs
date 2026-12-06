//! The app's commands: every action the command palette lists and the
//! keyboard reaches, in one table. A command has a title, a group, an
//! optional shortcut, and what it does; the palette and the shortcuts both
//! read them from here, so a new command is one more entry.

use crate::{
    nav::{AddStep, Mailbox, Nav, SettingsSection, Tab},
    store::{Preferences, ThemeMode},
};

/// A command of the app.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Command {
    /// Shows a mailbox in the mail.
    GoTo(Mailbox),
    /// Opens the contacts' tab.
    Contacts,
    /// Opens the dialog that adds an account.
    AddAccount,
    /// Opens the settings at a section.
    Settings(SettingsSection),
    /// Shows the app light, dark, or as the system is.
    Theme(ThemeMode),
    /// Closes the tab shown.
    CloseTab,
    /// Opens the command palette.
    Palette,
}

/// A group of the palette, in its order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) enum Group {
    GoTo,
    Accounts,
    Settings,
    Theme,
    View,
}

impl Group {
    /// The locale key of its heading.
    pub(crate) fn label(self) -> &'static str {
        match self {
            Group::GoTo => "command.group.go_to",
            Group::Accounts => "command.group.accounts",
            Group::Settings => "command.group.settings",
            Group::Theme => "command.group.theme",
            Group::View => "command.group.view",
        }
    }
}

/// What the commands act on.
#[derive(Clone, Copy)]
pub(crate) struct Context {
    pub(crate) nav: Nav,
    pub(crate) prefs: Preferences,
}

impl Command {
    /// Every command, in the palette's order.
    pub(crate) fn all() -> Vec<Command> {
        let mut all: Vec<Command> = Mailbox::ALL.into_iter().map(Command::GoTo).collect();
        all.push(Command::Contacts);
        all.push(Command::AddAccount);
        all.extend(SettingsSection::ALL.map(Command::Settings));
        all.extend([ThemeMode::System, ThemeMode::Light, ThemeMode::Dark].map(Command::Theme));
        all.push(Command::CloseTab);
        all
    }

    /// The locale key of its title. The group's heading says what kind of
    /// command it is, so the title names just its object.
    pub(crate) fn title(self) -> &'static str {
        match self {
            Command::GoTo(mailbox) => mailbox.label(),
            Command::Contacts => "contacts.title",
            Command::AddAccount => "accounts.add",
            Command::Settings(section) => section.label(),
            Command::Theme(ThemeMode::System) => "appearance.mode.system",
            Command::Theme(ThemeMode::Light) => "appearance.mode.light",
            Command::Theme(ThemeMode::Dark) => "appearance.mode.dark",
            Command::CloseTab => "command.close_tab",
            Command::Palette => "command.palette",
        }
    }

    pub(crate) fn group(self) -> Group {
        match self {
            Command::GoTo(_) | Command::Contacts => Group::GoTo,
            Command::AddAccount => Group::Accounts,
            Command::Settings(_) => Group::Settings,
            Command::Theme(_) => Group::Theme,
            Command::CloseTab | Command::Palette => Group::View,
        }
    }

    /// Its key chord (`keymap` notation: `mod` is Command on macOS, Control
    /// elsewhere), on the desktops.
    pub(crate) fn shortcut(self) -> Option<&'static str> {
        match self {
            Command::Settings(SettingsSection::Accounts) => Some("mod+,"),
            Command::CloseTab => Some("mod+w"),
            Command::Palette => Some("mod+k"),
            _ => None,
        }
    }

    /// Whether it does something now: closing needs a closable tab shown.
    pub(crate) fn available(self, cx: Context) -> bool {
        match self {
            Command::CloseTab => cx.nav.active().closable(),
            _ => true,
        }
    }

    /// Whether it is the choice of a set that holds now: the theme in use.
    pub(crate) fn checked(self, cx: Context) -> bool {
        match self {
            Command::Theme(mode) => cx.prefs.theme_mode() == mode,
            _ => false,
        }
    }

    pub(crate) fn run(self, cx: Context) {
        let Context { nav, prefs } = cx;
        match self {
            Command::GoTo(mailbox) => nav.select_mailbox(mailbox),
            Command::Contacts => nav.activate(Tab::Contacts),
            Command::AddAccount => nav.open_add_account(AddStep::Choose),
            Command::Settings(section) => nav.open_settings(section),
            Command::Theme(mode) => prefs.set_theme_mode(mode),
            Command::CloseTab => nav.close(nav.active()),
            Command::Palette => nav.open_palette(),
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
        for command in Command::all().into_iter().chain([Command::Palette]) {
            assert!(english.contains_key(command.title()), "{command:?}");
            assert!(english.contains_key(command.group().label()), "{command:?}");
        }
    }

    /// One chord runs one command: a second binding would shadow the first.
    #[test]
    fn no_two_commands_share_a_shortcut() {
        let mut seen = HashSet::new();
        for command in Command::all().into_iter().chain([Command::Palette]) {
            if let Some(chord) = command.shortcut() {
                assert!(seen.insert(chord), "{chord} twice");
            }
        }
    }

    /// The palette lists its commands group by group, as its headings say.
    #[test]
    fn the_palette_order_keeps_each_group_together() {
        let groups: Vec<Group> = Command::all().into_iter().map(Command::group).collect();
        let mut sorted = groups.clone();
        sorted.sort();
        assert_eq!(groups, sorted);
    }
}
