//! A key chord as the platform writes it: `⌘K` on Apple's platforms,
//! `Ctrl+K` elsewhere.

use nsh_base::theme;
use nsh_core::prelude::*;

use super::tokens::small_radius;

/// The platform-formatted chord at the end of a control or command row.
pub(super) fn kbd(label: impl IntoReactive<SharedString>) -> Text {
    text(label)
        .flex_shrink(0.0)
        .px_1()
        .py(px(1.0))
        .rounded(small_radius)
        .bg(move || theme().foreground.opacity(0.055))
        .text_xs()
        .tabular_nums()
        .text_color(move || theme().muted_foreground)
}
