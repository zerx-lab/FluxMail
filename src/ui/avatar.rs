//! A person's or an account's avatar: their picture where there is one,
//! else their initials on a quiet disc.

use nsh_base::{AvatarElement, avatar as base_avatar, theme};
use nsh_core::prelude::*;

use super::tokens::{AVATAR_SIZE, ENVELOPE_AVATAR_SIZE};

/// The avatar of `name` (tracked) at a row's size: the first letters of
/// its first two words, or its first character in scripts without spaces.
/// Decorative: the row beside it names who it is.
pub(crate) fn avatar(name: impl Fn() -> String + 'static) -> AvatarElement {
    sized(name, AVATAR_SIZE)
}

/// The avatar of a message's sender beside its envelope, larger than a
/// row's.
pub(crate) fn sender_avatar(name: impl Fn() -> String + 'static) -> AvatarElement {
    sized(name, ENVELOPE_AVATAR_SIZE)
}

fn sized(name: impl Fn() -> String + 'static, size: Points) -> AvatarElement {
    let large = size > AVATAR_SIZE;
    base_avatar()
        .name(move || Some(SharedString::from(name())))
        .accessibility_label(|| Some(SharedString::default()))
        .size(size)
        .flex_shrink(0.0)
        .rounded_full()
        .overflow_hidden()
        .fallback_style(move |s: nsh_core::element::StyleRefinement| {
            let s = s
                .size_full()
                .items_center()
                .justify_center()
                .bg(move || theme().primary.opacity(0.12))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(move || theme().primary);
            if large { s.text_sm() } else { s.text_xs() }
        })
}
