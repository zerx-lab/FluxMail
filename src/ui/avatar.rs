//! A person's or an account's avatar: their picture where there is one,
//! else their initials on a quiet disc.

use nsh_base::{AvatarElement, avatar as base_avatar, theme};
use nsh_core::prelude::*;

use super::tokens::AVATAR_SIZE;

/// The avatar of `name` (tracked): the first letters of its first two
/// words, or its first character in scripts without spaces. Decorative:
/// the row beside it names who it is.
pub(crate) fn avatar(name: impl Fn() -> String + 'static) -> AvatarElement {
    base_avatar()
        .name(move || Some(SharedString::from(name())))
        .accessibility_label(|| Some(SharedString::default()))
        .size(AVATAR_SIZE)
        .flex_shrink(0.0)
        .rounded_full()
        .overflow_hidden()
        .fallback_style(|s: nsh_core::element::StyleRefinement| {
            s.size_full()
                .items_center()
                .justify_center()
                .bg(move || theme().primary.opacity(0.12))
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(move || theme().primary)
        })
}
