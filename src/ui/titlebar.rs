//! The desktops' title bar, drawn by the app over the top of its window
//! (`TitleBarStyle::Hidden`). The system keeps its window buttons on every
//! desktop and draws them over the bar (macOS's traffic lights at the left,
//! Windows 11's caption buttons and GTK's window controls where the desktop
//! puts them); `nsh_base`'s title bar keeps the app's content clear of them
//! and makes the rest of the bar drag the window. The title sits where each
//! platform's own does: centered on macOS, at the start elsewhere.

use nsh_base::{theme, title_bar as base_title_bar};
use nsh_core::{
    element::{desktop::title_bar, os},
    platform::Os,
    prelude::*,
};

use super::tokens::GUTTER;
use crate::i18n::tr;

/// The bar, above the window's content; nothing in full screen, where the
/// system hides its title bar area too. Its background is the window's: on
/// glass the material shows through it as through the rest of the app.
pub(crate) fn titlebar() -> impl IntoElement {
    when(move || title_bar().top.0 > 0.0, bar)
}

fn bar() -> impl IntoElement {
    let centered = os() == Os::MacOs;
    base_title_bar().child(
        view()
            .flex_1()
            .flex_row()
            .items_center()
            .px(GUTTER)
            .when(centered, |row| row.justify_center())
            .child(
                text(tr("app.name"))
                    .truncate()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(move || theme().muted_foreground),
            ),
    )
}
