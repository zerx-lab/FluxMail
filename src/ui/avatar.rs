//! A person's or an account's avatar: their picture where there is one,
//! else their initials on a deterministic semantic palette disc.

use std::rc::Rc;

use nsh_base::{AvatarElement, avatar as base_avatar, theme};
use nsh_core::prelude::*;

use super::{
    motion::settle,
    tokens::{ENVELOPE_AVATAR_SIZE, LIST_AVATAR_SIZE, UNREAD_DOT},
};

const AVATAR_TOKENS: [&str; 6] = [
    "avatar-1", "avatar-2", "avatar-3", "avatar-4", "avatar-5", "avatar-6",
];

/// Deterministic semantic avatar background color from a stable key (name or address).
pub(crate) fn avatar_color(key: &str) -> AdaptiveColor {
    let hash = key.bytes().fold(5381_u32, |acc, byte| {
        acc.wrapping_mul(33).wrapping_add(u32::from(byte))
    });
    let index = usize::try_from(hash % 6).unwrap_or(0);
    let token = AVATAR_TOKENS.get(index).copied().unwrap_or("avatar-1");
    theme().color(token).unwrap_or(theme().primary)
}

fn avatar_foreground() -> AdaptiveColor {
    theme()
        .color("avatar-foreground")
        .unwrap_or(theme().primary_foreground)
}

/// A message row's avatar with an optional unread dot overlaid at its top-left corner.
pub(crate) fn list_avatar(
    name: impl Fn() -> String + Copy + 'static,
    unread: impl Fn() -> bool + Copy + 'static,
) -> impl IntoElement {
    list_avatar_styled(name, unread, false)
}

/// The quieter avatar on a desktop mailbox row: the unread dot stays clear,
/// while the disc itself steps back and reads especially softly when read.
pub(crate) fn quiet_list_avatar(
    name: impl Fn() -> String + Copy + 'static,
    unread: impl Fn() -> bool + Copy + 'static,
) -> impl IntoElement {
    list_avatar_styled(name, unread, true)
}

fn list_avatar_styled(
    name: impl Fn() -> String + Copy + 'static,
    unread: impl Fn() -> bool + Copy + 'static,
    quiet: bool,
) -> impl IntoElement {
    let reduced = reduce_motion();
    let dot = settle(
        view()
            .absolute()
            .top(px(-1.0))
            .left(px(-1.0))
            .size(UNREAD_DOT)
            .rounded_full()
            .bg(move || theme().primary)
            .border(px(1.5))
            .border_color(move || theme().card)
            .opacity(move || if unread() { 1.0_f32 } else { 0.0 })
            .scale(move || if unread() { 1.0_f32 } else { 0.4 }),
        reduced,
    );
    let avatar = if quiet {
        sized_with_weight(name, LIST_AVATAR_SIZE, FontWeight::MEDIUM)
            .opacity(move || if unread() { 0.88_f32 } else { 0.62_f32 })
            .into_element()
    } else {
        sized(name, LIST_AVATAR_SIZE).into_element()
    };
    view()
        .relative()
        .size(LIST_AVATAR_SIZE)
        .flex_shrink(0.0)
        .child(avatar)
        .child(dot)
}

/// A person's avatar in a row of people (a contact), a message row's size.
pub(crate) fn person_avatar(name: impl Fn() -> String + 'static) -> AvatarElement {
    sized(name, LIST_AVATAR_SIZE)
}

/// The avatar of a message's sender beside its envelope, larger than a
/// row's.
pub(crate) fn sender_avatar(name: impl Fn() -> String + 'static) -> AvatarElement {
    sized(name, ENVELOPE_AVATAR_SIZE)
}

fn sized(name: impl Fn() -> String + 'static, size: Points) -> AvatarElement {
    sized_with_weight(name, size, FontWeight::SEMIBOLD)
}

fn sized_with_weight(
    name: impl Fn() -> String + 'static,
    size: Points,
    weight: FontWeight,
) -> AvatarElement {
    let large = size >= ENVELOPE_AVATAR_SIZE;
    let name: Rc<dyn Fn() -> String> = Rc::new(name);
    let name_for_bg = Rc::clone(&name);
    base_avatar()
        .name(move || Some(SharedString::from(name())))
        .accessibility_label(|| Some(SharedString::default()))
        .size(size)
        .flex_shrink(0.0)
        .rounded_full()
        .overflow_hidden()
        .fallback_style(move |s: nsh_core::element::StyleRefinement| {
            let name_for_bg = Rc::clone(&name_for_bg);
            let s = s
                .size_full()
                .items_center()
                .justify_center()
                .bg(move || avatar_color(&name_for_bg()))
                .font_weight(weight)
                .text_color(avatar_foreground);
            if large { s.text_sm() } else { s.text_xs() }
        })
}
