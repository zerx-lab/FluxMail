//! The commands' shortcuts and palette wherever a keyboard reaches them:
//! the workbench on the desktops, and the mail or the welcome on a phone or
//! tablet with a keyboard attached.

use nsh_core::prelude::*;

use super::contacts::provide_book;
use crate::{
    commands::{Command, Context, Panes},
    extensions::ensure_extensions,
    i18n::tr,
    nav::{ComposeRequest, ensure_nav},
    store::{Store, use_preferences, use_store},
    ui::{self, PaletteItem},
};

/// Binds every command's shortcut, and `mod+n` for a new message (a new
/// contact while `contacts_shown`), for as long as the caller's owner lives.
pub(super) fn bind_command_keys(
    store: Store,
    cx: Context,
    contacts_shown: impl Fn() -> bool + 'static,
) {
    for command in Command::all().into_iter().chain([Command::Palette]) {
        if !command.available_on_target() {
            continue;
        }
        if let Some(chord) = command.shortcut(cx.extensions) {
            on_key(&chord, move |_| {
                if let Some(command) = command.for_shortcut(cx) {
                    command.run(cx);
                }
            });
        }
    }
    on_key("mod+n", move |_| {
        if contacts_shown() {
            Command::NewContact.run(cx);
            return;
        }
        let can_send = store
            .accounts()
            .iter()
            .any(|account| account.settings.is_some());
        if can_send {
            cx.nav.open_compose(ComposeRequest::New);
        }
    });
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
                    label: command.title_label(cx.extensions).resolve().to_string(),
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
    let store = use_store();
    let nav = ensure_nav();
    let book = provide_book();
    let cx = Context {
        nav,
        prefs: use_preferences(),
        extensions: ensure_extensions(),
        residency: None,
        panes: Panes::new(),
    };
    bind_command_keys(store, cx, move || {
        untracked(move || {
            book.open.get_untracked()
                && !nav.settings_page_open()
                && nav.extension_page().is_none()
                && nav.standalone_page().is_none()
                && !(nav.mobile_composer_id().is_some() && !nav.composer_suspended())
        })
    });
    when(move || nav.palette_open(), move || command_palette(cx))
}
