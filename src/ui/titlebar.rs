//! The desktops' title bar, drawn by the app over the top of its window
//! (`TitleBarStyle::Hidden`). The system draws macOS's traffic lights and
//! GTK's window controls over the bar, and `nsh_base`'s title bar keeps the
//! app's content clear of them; on Windows the app draws the caption buttons
//! ([`super::window_controls`]). The rest of the bar drags the window. The
//! title sits where each platform's own does: centered on macOS, at the
//! start elsewhere.

use nsh_base::{theme, title_bar as base_title_bar};
use nsh_core::{
    desktop::WindowMode,
    element::{
        desktop::{current_window, title_bar},
        os,
    },
    platform::Os,
    prelude::*,
};

use super::{tokens::GUTTER, window_controls::caption_controls};
use crate::i18n::tr;

/// The bar, above the window's content; nothing in full screen, where the
/// system hides its title bar area too. Its background is the window's: on
/// glass the material shows through it as through the rest of the app.
/// Windows reports no title bar area for a see-through window, so there the
/// window's mode decides.
pub(crate) fn titlebar() -> impl IntoElement {
    let win = current_window();
    when(
        move || {
            if os() == Os::Windows {
                win.state()
                    .is_none_or(|state| state.mode != WindowMode::FullScreen)
            } else {
                title_bar().top.0 > 0.0
            }
        },
        bar,
    )
}

fn bar() -> impl IntoElement {
    let centered = os() == Os::MacOs;
    base_title_bar()
        .child(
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
        .child(caption_controls())
}
