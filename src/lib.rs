//! The app's Rust UI: its root component, which `nsh run`, `nsh package`
//! and `cargo run` mount.
//!
//! Layers, from the engine up: [`backend`] (the protocol a mail engine
//! speaks, however it is reached), [`store`] (the only owner of shared state,
//! as signals: mail and the person's preferences), [`ui`] (tokens, theme,
//! chrome and styled controls) and [`pages`] (surfaces built from `ui`,
//! reading the store). [`i18n`] holds the translations every text goes
//! through; [`nav`] where the person is.

mod backend;
mod i18n;
mod nav;
mod pages;
mod store;
mod ui;

use nsh_base::theme;
use nsh_core::element::{Root, desktop::window as app_window};
use nsh_core::prelude::*;

use crate::{
    nav::{Nav, SettingsTab},
    store::{Load, Preferences},
};

/// The app's UI set (`nsh.json` `"rust"`): what a TSX entry may import from
/// `fluxmail/native` (`README.md`, "Adding a TSX entry").
#[native_module("fluxmail/native")]
fn native(registry: &mut Registry) {
    registry.register::<App>();
}

/// The root as this crate mounts it (`cargo run`, the Rust tests): [`App`]
/// with the theme and translations `nsh run`'s generated root compiles in
/// from `nsh.json` `"theme"` and `locales/`.
pub fn root() -> Root {
    Root::of::<App>()
        .tokens(ui::theme::app_theme(store::Palette::default()).into_tokens())
        .translations(i18n::translations())
}

/// What the main window shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Surface {
    /// The store is on its way to its backend, or failed to reach it.
    Status,
    /// Ready, with no account yet.
    Welcome,
    /// Ready, with accounts: the mail's columns.
    Mail,
}

/// The application's root component: the main window's content on the
/// desktops, the app's screen off them. It opens the default backend, loads
/// the person's preferences and puts them on the surface, and gives both to
/// every page below it. The settings open in a window of their own on the
/// desktops (Command or Control and comma, as everywhere there).
#[component]
pub fn App() -> impl IntoElement {
    let store = store::Store::start(backend::open_default);
    provide_context(store);
    let prefs = Preferences::load();
    provide_context(prefs);
    ui::appearance::apply(prefs);
    let nav = Nav::new();
    if is_desktop() {
        on_key("mod+,", move |_| nav.open_settings(SettingsTab::Accounts));
    }
    // Changes only when the window turns to another surface, not with
    // every account added or removed.
    let surface = computed(move || match store.load() {
        Load::Ready if store.accounts().is_empty() => Surface::Welcome,
        Load::Ready => Surface::Mail,
        Load::Loading | Load::Failed(_) => Surface::Status,
    });
    let content = move || {
        view()
            .flex_1()
            .text_color(move || theme().foreground)
            .child(ui::appearance::window_glass(prefs))
            .child(dynamic(move || {
                let shown = match surface.get() {
                    Surface::Status => pages::status(store).into_element(),
                    Surface::Welcome => pages::welcome(store, nav).into_element(),
                    Surface::Mail => pages::mail(nav).into_element(),
                };
                ui::cross_fade(shown).flex_1()
            }))
            .child(is_desktop().then(|| pages::settings_window(nav)))
    };
    // One declaration everywhere: off the desktops `window()` shows its
    // content in the app's one surface. On the desktops the window draws no
    // title bar of its own and, with the glass on, is transparent over the
    // system's material, which each surface tints itself. It opens where
    // the person left it: its size, place and mode (NSH keeps them).
    app_window()
        .id("main")
        .restore_bounds(true)
        .attributes(ui::appearance::window_attributes(prefs))
        .content(content)
}
