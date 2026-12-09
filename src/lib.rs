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
mod commands;
mod i18n;
mod mail_security;
mod nav;
mod pages;
mod store;
mod ui;

use nsh_base::theme;
use nsh_core::element::{Root, desktop::window as app_window};
use nsh_core::prelude::*;

use crate::{
    nav::Nav,
    store::{Load, Preferences},
};

/// The app's UI set (`nsh.json` `"rust"`): what a TSX entry may import from
/// `fluxmail/native` (`README.md`, "Adding a TSX entry").
#[native_module("fluxmail/native")]
fn native(registry: &mut Registry) {
    registry.register::<App>();
}

/// The root as this crate mounts it (`cargo run`, `nsh run`): [`App`]
/// with the theme and translations `nsh run`'s generated root compiles in
/// from `nsh.json` `"theme"` and `locales/`.
pub fn root() -> Root {
    configure_root(Root::of::<App>())
}

/// The root for integration tests (`tests/*.rs`): identical to [`root`],
/// except secrets stay in an in-memory store instead of the system keychain.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)]
pub fn test_root() -> Root {
    configure_root(Root::of::<TestApp>())
}

fn configure_root(root: Root) -> Root {
    root.tokens(ui::theme::app_theme(store::Palette::default()).into_tokens())
        .translations(i18n::translations())
        .main_window(ui::appearance::main_window_options())
}

/// What the main window shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Surface {
    /// The store is on its way to its backend, or failed to reach it.
    Status,
    /// Ready, on the desktops: the workbench, whose mail tab is the
    /// welcome until there is an account.
    Workbench,
    /// Ready, with no account yet (phones and tablets).
    Welcome,
    /// Ready, with accounts: the mail's columns (phones and tablets).
    Mail,
}

/// The application's root component: the main window's content on the
/// desktops, the app's screen off them. It opens the default backend, loads
/// the person's preferences and puts them on the surface, and gives both to
/// every page below it. The desktops show the workbench, with the
/// settings as one of its tabs; elsewhere the welcome or the mail, with
/// the settings as a page over them.
#[component]
pub fn App() -> impl IntoElement {
    app_shell(backend::open_default)
}

#[cfg(not(target_arch = "wasm32"))]
#[component]
fn TestApp() -> impl IntoElement {
    app_shell(backend::open_ephemeral)
}

fn app_shell(
    open: fn() -> backend::BoxFuture<Result<backend::SharedBackend, fluxmail_proto::Failure>>,
) -> impl IntoElement {
    let store = store::Store::start(open);
    provide_context(store);
    let prefs = Preferences::load();
    provide_context(prefs);
    ui::appearance::apply(prefs);
    let nav = Nav::new();
    // Changes only when the window turns to another surface, not with
    // every account added or removed.
    let surface = computed(move || match store.load() {
        Load::Loading | Load::Failed(_) => Surface::Status,
        Load::Ready if is_desktop() => Surface::Workbench,
        Load::Ready if !store.has_accounts() => Surface::Welcome,
        Load::Ready => Surface::Mail,
    });
    let content = move || {
        view()
            .flex_1()
            .text_color(move || theme().foreground)
            .child(ui::appearance::window_glass(prefs))
            .child(dynamic(move || {
                let shown = match surface.get() {
                    Surface::Status => pages::status(store).into_element(),
                    Surface::Workbench => pages::workbench(store, nav, prefs).into_element(),
                    Surface::Welcome => pages::welcome(nav).into_element(),
                    Surface::Mail => pages::mail(store, nav).into_element(),
                };
                ui::cross_fade(shown).flex_1()
            }))
            // The workbench holds the dialog itself, under its palette.
            .child((!is_desktop()).then(|| pages::add_account_dialog(store, nav)))
            .child(ui::notification_layer(store.notifications(), None))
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
