//! The commands' shortcuts and palette wherever a keyboard reaches them:
//! the workbench on the desktops, and the mail or the welcome on a phone or
//! tablet with a keyboard attached.

use std::rc::Rc;

use nsh_core::prelude::*;

use super::contacts::provide_book;
use crate::{
    commands::{Command, Context, MailTargets, Panes},
    extensions::ensure_extensions,
    i18n::tr,
    nav::ensure_nav,
    store::use_preferences,
    ui::{self, PaletteItem},
};

/// Binds every command's shortcuts for as long as the caller's owner lives.
/// The one of a new message makes a new contact while `contacts_shown`.
pub(super) fn bind_command_keys(cx: Context, contacts_shown: impl Fn() -> bool + 'static) {
    let contacts_shown = Rc::new(contacts_shown);
    for command in Command::all().into_iter().chain([Command::Palette]) {
        if !command.available_on_target() {
            continue;
        }
        let aliases = match command {
            Command::Message(action) => action.aliases(),
            _ => &[],
        };
        // Typing is about the text, never about the message behind it.
        let options = KeyOptions {
            when: if matches!(command, Command::Message(action) if action.changes_message())
                || matches!(command, Command::Triage(_))
            {
                nsh_core::keymap::When::NotEditing
            } else {
                nsh_core::keymap::When::Always
            },
            ..Default::default()
        };
        let chords = command.builtin_shortcut().into_iter();
        for chord in chords.chain(aliases.iter().copied()) {
            let contacts_shown = Rc::clone(&contacts_shown);
            on_key_with(chord, options, move |_| {
                untracked(|| {
                    if command.acts_on_page() && cx.nav.palette_open() {
                        return;
                    }
                    let command = if command == Command::Compose && contacts_shown() {
                        Command::NewContact
                    } else {
                        command
                    };
                    if let Some(command) = command.for_shortcut(cx) {
                        command.run(cx);
                    }
                });
            });
        }
    }
}

/// The command palette over the window: every built-in and dynamically
/// registered command that applies now, in the language shown.
pub(super) fn command_palette(cx: Context) -> impl IntoElement {
    ui::palette(
        tr("command.palette"),
        tr("command.placeholder"),
        tr("command.empty"),
        move || {
            Command::all_with(cx.extensions)
                .into_iter()
                .enumerate()
                .filter(|(_, command)| command.available(cx))
                .map(|(index, command)| PaletteItem {
                    id: index.to_string(),
                    label: command.title_label(cx).resolve().to_string(),
                    group: nsh_core::t!(command.group(cx.extensions).label()),
                    shortcut: command.shortcut(cx.extensions),
                    checked: command.checked(cx),
                })
                .collect()
        },
        move |id| {
            let all = Command::all_with(cx.extensions);
            let command = id
                .parse::<usize>()
                .ok()
                .and_then(|index| all.get(index).copied());
            if let Some(command) = command {
                command.run(cx);
            }
        },
        move || cx.nav.close_palette(),
    )
}

/// The shortcuts and the palette off the desktops, where a keyboard may be
/// attached to a tablet or phone. The window there is the system's: it has
/// no command that closes it.
pub(crate) fn mobile_commands() -> impl IntoElement {
    let nav = ensure_nav();
    let book = provide_book();
    let cx = Context {
        nav,
        prefs: use_preferences(),
        extensions: ensure_extensions(),
        residency: None,
        panes: Panes::new(),
        mail: use_context::<MailTargets>().unwrap_or_else(MailTargets::new),
    };
    bind_command_keys(cx, move || {
        untracked(move || {
            book.open.get_untracked()
                && !nav.settings_page_open()
                && !nav.attachment_page_open()
                && nav.extension_page().is_none()
                && nav.standalone_page().is_none()
                && !(nav.mobile_composer_id().is_some() && !nav.composer_suspended())
        })
    });
    when(move || nav.palette_open(), move || command_palette(cx))
}
