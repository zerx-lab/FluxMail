//! The app's Rust UI: its root component, which `nsh run`, `nsh package`
//! and `cargo run` mount.
//!
//! Layers, from the engine up: [`backend`] (the protocol a mail engine
//! speaks, however it is reached), [`store`] (the only owner of shared state,
//! as signals: mail and the person's preferences), [`ui`] (tokens, theme,
//! chrome and styled controls) and [`pages`] (screens built from `ui`,
//! reading the store). [`i18n`] holds the translations every text goes
//! through; [`nav`] the pages open over the first.

mod backend;
mod i18n;
mod nav;
mod pages;
mod store;
mod ui;

use nsh_base::{nav_stack, theme};
use nsh_core::element::{Root, desktop::window as app_window};
use nsh_core::prelude::*;

use crate::{
    nav::{Nav, Route},
    store::Preferences,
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

/// The application's root component: the first window's content on the
/// desktops, the app's screen off them. It opens the default backend, loads
/// the person's preferences and puts them on the surface, and gives both to
/// every page below it.
#[component]
pub fn App() -> impl IntoElement {
    provide_context(store::Store::start(backend::open_default));
    let prefs = Preferences::load();
    provide_context(prefs);
    ui::appearance::apply(prefs);
    let nav = Nav::new();
    provide_context(nav);
    let content = move || {
        view()
            .flex_1()
            .bg(move || {
                theme()
                    .background
                    .opacity(ui::appearance::surface_opacity(prefs))
            })
            .text_color(move || theme().foreground)
            .child(is_desktop().then(ui::titlebar))
            .child(shell(nav))
    };
    // One declaration everywhere: off the desktops `window()` shows its
    // content in the app's one surface. On the desktops the window draws no
    // title bar of its own and, with the glass on, is transparent over the
    // system's material.
    app_window()
        .id("main")
        .attributes(ui::appearance::window_attributes(prefs))
        .content(content)
}

/// The navigation stack: the accounts page, and a page per open route.
fn shell(nav: Nav) -> impl IntoElement {
    nav_stack()
        .flex_1()
        .child(pages::accounts_page())
        .child(each(
            move || nav.routes(),
            |route: &Route| *route,
            move |route, index| {
                let page = match route.get_untracked() {
                    Route::Appearance => pages::appearance_page(),
                };
                // Back on iOS and Android is the system's: it pops the page
                // natively, and the routes (this one and those above) follow.
                page.on_dismiss(move || nav.truncate(index.get_untracked()))
            },
        ))
}
