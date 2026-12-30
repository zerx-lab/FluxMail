//! The macOS menu bar: the app's [`Command`]s under the usual menus, with
//! their shortcuts, following the language, the selection and what shows.
//!
//! A pressed key reaches the app's bindings before the menu bar, and one a
//! binding takes goes no further, so a shortcut runs its command once. The
//! menu's own shortcut acts only where no binding took the key.

use nsh_core::{
    desktop::{MenuRole, Shortcut},
    element::{
        desktop::{MenuItem, set_application_menu},
        os,
    },
    keymap::When,
    platform::Os,
    prelude::*,
};

use crate::{
    commands::{Command, Context, MessageAction, TriageAction},
    nav::{Mailbox, SettingsSection, Tab},
    store::ThemeMode,
};

/// One line of a menu's layout.
#[derive(Clone, Copy)]
enum Entry {
    /// A command, under its own title.
    Run(Command),
    /// A command under a title of the menu's.
    Titled(Command, &'static str),
    /// A standard item of the platform's, titled in the app's language.
    Role(MenuRole, &'static str),
    /// Shows or hides the sidebar.
    Sidebar,
    /// Every mailbox.
    Mailboxes,
    /// The extensions' workspaces.
    Workspaces,
    Submenu(&'static str, &'static [Entry]),
    Separator,
}

/// The menu bar: each menu's title and lines.
const MENUS: &[(&str, &[Entry])] = &[
    (
        "app.name",
        &[
            Entry::Role(MenuRole::About, "menu.about"),
            Entry::Run(Command::Update),
            Entry::Separator,
            Entry::Titled(
                Command::Settings(SettingsSection::Accounts),
                "menu.settings",
            ),
            Entry::Separator,
            Entry::Role(MenuRole::Hide, "menu.hide"),
            Entry::Role(MenuRole::HideOthers, "menu.hide_others"),
            Entry::Role(MenuRole::ShowAll, "menu.show_all"),
            Entry::Separator,
            Entry::Role(MenuRole::Quit, "tray.quit"),
        ],
    ),
    (
        "menu.file",
        &[
            Entry::Run(Command::Compose),
            Entry::Run(Command::NewEvent),
            Entry::Run(Command::NewContact),
            Entry::Run(Command::AddAccount),
            Entry::Separator,
            Entry::Run(Command::SyncMail),
            Entry::Run(Command::Message(MessageAction::Print)),
            Entry::Separator,
            Entry::Run(Command::ClosePane),
            Entry::Run(Command::CloseTab),
        ],
    ),
    (
        "menu.edit",
        &[
            Entry::Role(MenuRole::Undo, "menu.undo"),
            Entry::Role(MenuRole::Redo, "menu.redo"),
            Entry::Separator,
            Entry::Role(MenuRole::Cut, "menu.cut"),
            Entry::Role(MenuRole::Copy, "menu.copy"),
            Entry::Role(MenuRole::Paste, "menu.paste"),
            Entry::Role(MenuRole::SelectAll, "menu.select_all"),
            Entry::Separator,
            Entry::Run(Command::SearchMail),
        ],
    ),
    (
        "menu.view",
        &[
            Entry::Sidebar,
            Entry::Submenu(
                "settings.appearance",
                &[
                    Entry::Run(Command::Theme(ThemeMode::System)),
                    Entry::Run(Command::Theme(ThemeMode::Light)),
                    Entry::Run(Command::Theme(ThemeMode::Dark)),
                ],
            ),
            Entry::Separator,
            Entry::Run(Command::Palette),
            Entry::Separator,
            Entry::Run(Command::Message(MessageAction::ZoomIn)),
            Entry::Run(Command::Message(MessageAction::ZoomOut)),
            Entry::Run(Command::Message(MessageAction::ZoomFit)),
            Entry::Separator,
            Entry::Role(MenuRole::ToggleFullScreen, "menu.full_screen"),
        ],
    ),
    (
        "menu.go",
        &[
            Entry::Mailboxes,
            Entry::Separator,
            Entry::Run(Command::Calendar),
            Entry::Run(Command::Contacts),
            Entry::Run(Command::Attachments),
            Entry::Workspaces,
        ],
    ),
    (
        "menu.message",
        &[
            Entry::Run(Command::Message(MessageAction::Reply)),
            Entry::Run(Command::Message(MessageAction::ReplyAll)),
            Entry::Run(Command::Message(MessageAction::Forward)),
            Entry::Separator,
            Entry::Run(Command::Message(MessageAction::Archive)),
            Entry::Run(Command::Message(MessageAction::Move)),
            Entry::Run(Command::Message(MessageAction::Delete)),
            Entry::Separator,
            Entry::Run(Command::Message(MessageAction::ToggleRead)),
            Entry::Run(Command::Message(MessageAction::ToggleStar)),
            Entry::Run(Command::Triage(TriageAction::Pin)),
            Entry::Run(Command::Triage(TriageAction::Aside)),
            Entry::Run(Command::Triage(TriageAction::Mute)),
            Entry::Separator,
            Entry::Run(Command::Triage(TriageAction::Junk)),
            Entry::Run(Command::Triage(TriageAction::Block)),
            Entry::Run(Command::Triage(TriageAction::Review)),
        ],
    ),
    (
        "menu.window",
        &[
            Entry::Role(MenuRole::Minimize, "menu.minimize"),
            Entry::Role(MenuRole::Zoom, "menu.zoom"),
            Entry::Separator,
            // Not the `Close` role: it hides or quits as the person chose,
            // and `⌘W` is the tab's.
            Entry::Run(Command::CloseWindow),
        ],
    ),
];

/// A line of the bar as it shows now; the bar is set again only when one
/// changes.
#[derive(PartialEq)]
enum Line {
    Separator,
    Item(Item),
    Menu(String, Vec<Line>),
}

#[derive(PartialEq)]
struct Item {
    action: Action,
    label: String,
    shortcut: Option<&'static str>,
    enabled: bool,
    checked: Option<bool>,
}

/// What choosing an item does.
#[derive(Clone, Copy, PartialEq)]
enum Action {
    Command(Command),
    Role(MenuRole),
    Sidebar,
}

/// Sets the application menu on macOS and keeps it current while the
/// caller's owner lives. Call it before the commands' keys are bound: the
/// bindings made here must be the older ones.
pub(crate) fn install(cx: Context, has_sidebar: Memo<bool>) {
    if os() != Os::MacOs {
        return;
    }
    for &(_, entries) in MENUS {
        keep_from_typing(entries);
    }
    let bar = computed(move || {
        MENUS
            .iter()
            .map(|&(title, entries)| {
                Line::Menu(nsh_core::t!(title), lines(entries, cx, has_sidebar))
            })
            .collect::<Vec<_>>()
    });
    effect(move || {
        bar.with(|bar| {
            set_application_menu(
                bar.iter()
                    .map(|line| menu_item(line, cx))
                    .collect::<Vec<_>>(),
            );
        });
    });
}

/// The menu bar takes a key before a text field does, so the chords the
/// commands leave to a field with the focus would reach their items. These
/// bindings, older than the commands' own, take them then and do nothing;
/// choosing an item with the pointer still runs its command.
fn keep_from_typing(entries: &[Entry]) {
    for &entry in entries {
        match entry {
            Entry::Run(command) if command.skips_typing() => {
                if let Some(chord) = accelerator(command, false) {
                    let options = KeyOptions {
                        when: When::Always,
                        ..Default::default()
                    };
                    on_key_with(chord, options, |_| {});
                }
            }
            Entry::Submenu(_, entries) => keep_from_typing(entries),
            _ => {}
        }
    }
}

/// The key a command's item shows: its own, when the chord holds Command or
/// Control. A bare key (Backspace) as a menu's shortcut would be taken from
/// text fields. On the contacts, the key of a new message makes a contact,
/// as `bind_command_keys` has it.
fn accelerator(command: Command, contacts_shown: bool) -> Option<&'static str> {
    let command = match command {
        Command::Compose if contacts_shown => return None,
        Command::NewContact if contacts_shown => Command::Compose,
        command => command,
    };
    command.builtin_shortcut().filter(|chord| {
        Shortcut::parse(chord, true).is_ok_and(|shortcut| shortcut.meta || shortcut.ctrl)
    })
}

/// Whether choosing `command` does something now, as its key does: a dialog
/// or the palette over the page keeps the page's commands and what closes
/// a tab or a pane out of reach.
fn enabled(command: Command, cx: Context) -> bool {
    !(command.acts_on_page() && cx.nav.palette_open())
        && command.available(cx)
        && (!matches!(command, Command::CloseTab | Command::ClosePane)
            || Command::CloseTab.for_shortcut(cx).is_some())
}

/// The lines of `entries` as they show now (tracked).
fn lines(entries: &[Entry], cx: Context, has_sidebar: Memo<bool>) -> Vec<Line> {
    let mut lines_now = Vec::with_capacity(entries.len());
    for &entry in entries {
        match entry {
            Entry::Run(command) => {
                let label = command.title_label(cx).resolve().to_string();
                lines_now.push(command_line(command, label, cx));
            }
            Entry::Titled(command, title) => {
                lines_now.push(command_line(command, nsh_core::t!(title), cx));
            }
            Entry::Role(role, title) => lines_now.push(Line::Item(Item {
                action: Action::Role(role),
                label: nsh_core::t!(title),
                shortcut: None,
                enabled: true,
                checked: None,
            })),
            Entry::Sidebar => lines_now.push(Line::Item(Item {
                action: Action::Sidebar,
                label: nsh_core::t!(if cx.nav.sidebar_open() {
                    "workbench.hide_sidebar"
                } else {
                    "workbench.show_sidebar"
                }),
                shortcut: None,
                enabled: has_sidebar.get(),
                checked: None,
            })),
            Entry::Mailboxes => lines_now.extend(Mailbox::ALL.map(|mailbox| {
                let command = Command::GoTo(mailbox);
                command_line(command, command.title_label(cx).resolve().to_string(), cx)
            })),
            Entry::Workspaces => {
                lines_now.extend(cx.extensions.workspaces().into_iter().map(|workspace| {
                    let command = Command::GoToExtension(workspace.id);
                    command_line(command, command.title_label(cx).resolve().to_string(), cx)
                }));
            }
            Entry::Submenu(title, entries) => lines_now.push(Line::Menu(
                nsh_core::t!(title),
                lines(entries, cx, has_sidebar),
            )),
            Entry::Separator => lines_now.push(Line::Separator),
        }
    }
    lines_now
}

fn command_line(command: Command, label: String, cx: Context) -> Line {
    Line::Item(Item {
        action: Action::Command(command),
        label,
        shortcut: accelerator(command, cx.nav.active() == Tab::Contacts),
        enabled: enabled(command, cx),
        checked: matches!(command, Command::Theme(_)).then(|| command.checked(cx)),
    })
}

fn menu_item(line: &Line, cx: Context) -> MenuItem {
    match line {
        Line::Separator => MenuItem::separator(),
        Line::Menu(title, lines) => {
            MenuItem::submenu(title.as_str(), lines.iter().map(|line| menu_item(line, cx)))
        }
        Line::Item(item) => {
            let label = item.label.as_str();
            let mut native = match item.action {
                Action::Role(role) => MenuItem::role(role).label(label),
                Action::Sidebar => MenuItem::new(label).on_select(move || cx.nav.toggle_sidebar()),
                // Asked again: what the item was made from may have changed.
                Action::Command(command) => MenuItem::new(label).on_select(move || {
                    if enabled(command, cx) {
                        command.run(cx);
                    }
                }),
            };
            if let Some(chord) = item.shortcut {
                native = native.shortcut(chord);
            }
            if let Some(checked) = item.checked {
                native = native.checked(checked);
            }
            native.disabled(!item.enabled)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    /// The shortcuts the bar's items show: the commands' and the roles'.
    fn shortcuts(entries: &[Entry], contacts_shown: bool, found: &mut Vec<Shortcut>) {
        let of = |command| {
            accelerator(command, contacts_shown).map(|chord| Shortcut::parse(chord, true).unwrap())
        };
        for &entry in entries {
            match entry {
                Entry::Run(command) | Entry::Titled(command, _) => found.extend(of(command)),
                Entry::Role(role, _) => found.extend(role.shortcut(true)),
                Entry::Mailboxes => {
                    found.extend(Mailbox::ALL.map(Command::GoTo).into_iter().filter_map(of));
                }
                Entry::Submenu(_, entries) => shortcuts(entries, contacts_shown, found),
                Entry::Sidebar | Entry::Workspaces | Entry::Separator => {}
            }
        }
    }

    fn bar_shortcuts(contacts_shown: bool) -> Vec<Shortcut> {
        let mut found = Vec::new();
        for &(_, entries) in MENUS {
            shortcuts(entries, contacts_shown, &mut found);
        }
        found
    }

    /// A menu takes its shortcut from a text field, so none is a bare key.
    #[test]
    fn no_item_takes_a_bare_key() {
        for contacts_shown in [false, true] {
            for shortcut in bar_shortcuts(contacts_shown) {
                assert!(shortcut.meta || shortcut.ctrl, "{}", shortcut.label());
            }
        }
    }

    #[test]
    fn no_shortcut_is_on_two_items() {
        for contacts_shown in [false, true] {
            let mut seen = HashSet::new();
            for shortcut in bar_shortcuts(contacts_shown) {
                assert!(seen.insert(shortcut), "{} twice", shortcut.label());
            }
        }
    }
}
