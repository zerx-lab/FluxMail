//! A person's or an account's avatar: their picture where there is one,
//! else their initials on a softly lit tile, stable across the app.

use std::rc::Rc;

use nsh_base::{AvatarElement, avatar as base_avatar, theme};
use nsh_core::{element::ImageSrc, prelude::*};

use super::{
    motion::settle,
    tokens::{ENVELOPE_AVATAR_SIZE, UNREAD_DOT, list_avatar_size},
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

pub(super) fn avatar_foreground() -> AdaptiveColor {
    theme()
        .color("avatar-foreground")
        .unwrap_or(theme().primary_foreground)
}

/// Light only the leading corner. Initials keep full contrast even on read mail.
pub(super) fn lit_tile<S: Styled>(tile: S) -> S {
    tile.bg_linear(deg(145.0))
        .gradient_from(move || {
            theme()
                .color("avatar-sheen")
                .unwrap_or(AdaptiveColor::TRANSPARENT)
        })
        .gradient_to(AdaptiveColor::TRANSPARENT)
}

/// A message row's avatar with an optional unread dot overlaid at its top-left
/// corner. While `hidden`, only the dot's own narrow column is left, the dot
/// beside the row's first line.
pub(crate) fn list_avatar(
    name: impl Fn() -> SharedString + 'static,
    picture: impl Fn() -> Option<ImageSrc> + 'static,
    unread: impl Fn() -> bool + Copy + 'static,
    hidden: impl Fn() -> bool + Copy + 'static,
) -> impl IntoElement {
    let reduced = reduce_motion();
    let first_line = if is_desktop() { px(20.0) } else { px(24.0) };
    let beside = px((first_line.0 - UNREAD_DOT.0) / 2.0);
    let name = Rc::new(name);
    let picture = Rc::new(picture);
    let dot = settle(
        view()
            .absolute()
            .top(move || if hidden() { beside } else { px(-2.0) })
            .left(move || if hidden() { px(0.0) } else { px(-2.0) })
            .size(UNREAD_DOT)
            .rounded_full()
            .bg(move || theme().primary)
            .border(px(1.5))
            .border_color(move || {
                if hidden() {
                    theme().primary
                } else {
                    theme().card
                }
            })
            .opacity(move || if unread() { 1.0_f32 } else { 0.0 })
            .scale(move || if unread() { 1.0_f32 } else { 0.4 }),
        reduced,
    );
    view()
        .relative()
        .w(move || {
            if hidden() {
                UNREAD_DOT
            } else {
                list_avatar_size()
            }
        })
        .h(list_avatar_size())
        .flex_shrink(0.0)
        .child(when(
            move || !hidden(),
            move || {
                let (name, picture) = (Rc::clone(&name), Rc::clone(&picture));
                sized(move || name(), move || picture(), list_avatar_size())
            },
        ))
        .child(dot)
}

/// A person's avatar in the address book's rows: their picture where there
/// is one, else their initials.
pub(crate) fn contact_avatar(
    name: impl Fn() -> String + 'static,
    picture: impl Fn() -> Option<ImageSrc> + 'static,
) -> AvatarElement {
    sized(name, picture, px(40.0))
}

/// A person's avatar at the head of their card, larger than a row's.
pub(crate) fn hero_avatar(
    name: impl Fn() -> String + 'static,
    picture: impl Fn() -> Option<ImageSrc> + 'static,
) -> AvatarElement {
    sized(name, picture, HERO_AVATAR_SIZE)
}

const HERO_AVATAR_SIZE: Points = px(72.0);

/// The avatar of a message's sender beside its envelope, larger than a
/// row's: `picture` when it loads, else the initials of `name`.
pub(crate) fn sender_avatar(
    name: impl Fn() -> String + 'static,
    picture: impl Fn() -> Option<ImageSrc> + 'static,
) -> AvatarElement {
    sized(name, picture, ENVELOPE_AVATAR_SIZE)
}

fn sized<S: Into<SharedString> + AsRef<str> + 'static>(
    name: impl Fn() -> S + 'static,
    picture: impl Fn() -> Option<ImageSrc> + 'static,
    size: Points,
) -> AvatarElement {
    let large = size >= ENVELOPE_AVATAR_SIZE;
    let name = Rc::new(name);
    let name_for_bg = Rc::clone(&name);
    base_avatar()
        .src(picture)
        .image_class(|| Some(SharedString::from("object-cover")))
        .name(move || Some(name().into()))
        .accessibility_label(|| Some(SharedString::default()))
        .size(size)
        .flex_shrink(0.0)
        .rounded(px(size.0 / 4.0))
        .overflow_hidden()
        .fallback_style(move |s: nsh_core::element::StyleRefinement| {
            let name_for_bg = Rc::clone(&name_for_bg);
            let s = lit_tile(s)
                .items_center()
                .justify_center()
                .bg(move || avatar_color(name_for_bg().as_ref()))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(avatar_foreground);
            if size >= HERO_AVATAR_SIZE {
                s.text_2xl()
            } else if large {
                s.text_sm()
            } else {
                s.text_xs()
            }
        })
}
