//! A key chord as the platform writes it: `⌘K` on Apple's platforms,
//! `Ctrl+K` elsewhere.

use nsh_base::theme;
use nsh_core::prelude::*;

/// The chord `keys` (`keymap` notation, `mod+k`), quiet and small, at the
/// end of the control or row whose command it runs.
pub(crate) fn kbd(keys: &'static str) -> Text {
    text(key_label(keys))
        .flex_shrink(0.0)
        .text_xs()
        .tabular_nums()
        .text_color(move || theme().muted_foreground)
}
