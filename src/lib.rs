//! The app's Rust UI: its root component, which `nsh run`, `nsh package`
//! and `cargo run` mount.
//!
//! Layers, from the engine up: [`backend`] (the protocol a mail engine
//! speaks, however it is reached), [`store`] (the only owner of shared state,
//! as signals), [`ui`] (tokens and styled controls) and [`pages`] (screens
//! built from `ui`, reading the store).

mod backend;
mod pages;
mod store;
mod ui;

use nsh_base::{nav_stack, theme};
use nsh_core::element::desktop::window as app_window;
use nsh_core::prelude::*;

/// The app's UI set (`nsh.json` `"rust"`): what a TSX entry may import from
/// `fluxmail/native` (`README.md`, "Adding a TSX entry").
#[native_module("fluxmail/native")]
fn native(registry: &mut Registry) {
    registry.register::<App>();
}

/// The application's root component: the first window's content on the
/// desktops, the app's screen off them. It opens the default backend and
/// gives the store to every page below it.
#[component]
pub fn App() -> impl IntoElement {
    provide_context(store::Store::start(backend::open_default));
    let content = move || {
        view()
            .flex_1()
            .bg(move || theme().background)
            .text_color(move || theme().foreground)
            .child(nav_stack().flex_1().child(pages::accounts_page()))
    };
    // One declaration everywhere: off the desktops `window()` shows its
    // content in the app's one surface.
    app_window().id("main").content(content)
}
