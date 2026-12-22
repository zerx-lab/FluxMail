//! What the security settings add to the shared controls: the row of a key
//! or certificate, the row of a small trust entry with its one command, and
//! a block of text that is compared or copied rather than read.

use nsh_base::{ButtonElement, button as base_button, theme};
use nsh_core::prelude::*;

use super::{
    button::success_color,
    icon::{Icon, IconSize, icon},
    motion::settle,
    tokens::{HAIRLINE, RING_WIDTH, control_height, small_radius},
};

/// What a key's status means, which decides its color.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum KeyTone {
    /// Nothing to act on.
    Quiet,
    /// Confirmed by the person.
    Good,
    /// The key no longer works.
    Bad,
}

fn tone_color(tone: KeyTone) -> AdaptiveColor {
    match tone {
        KeyTone::Quiet => theme().muted_foreground,
        KeyTone::Good => success_color(),
        KeyTone::Bad => theme().destructive,
    }
}

/// A key or certificate: whose it is, what it is, how it stands, and a
/// chevron, since it opens the key's page. Screen readers hear the three
/// texts as its name.
pub(crate) fn key_row(
    glyph: impl Fn() -> Icon + 'static,
    title: impl Fn() -> String + Copy + 'static,
    detail: impl Fn() -> String + Copy + 'static,
    status: impl Fn() -> String + Copy + 'static,
    tone: impl Fn() -> KeyTone + 'static,
) -> ButtonElement {
    let row = base_button()
        .accessibility_label(move || {
            Some(SharedString::from(format!(
                "{}, {}, {}",
                title(),
                detail(),
                status()
            )))
        })
        .flex_row()
        .items_center()
        .gap_3()
        .min_h(control_height())
        .px_3()
        .py_2()
        .rounded(small_radius)
        .hover(|s| s.bg(move || theme().accent))
        .active(|s| s.bg(move || theme().secondary))
        .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring));
    settle(row, reduce_motion())
        // Tracked: a virtual list reuses the row for another key.
        .child(dynamic(move || {
            icon(glyph(), IconSize::Md).text_color(move || theme().muted_foreground)
        }))
        .child(labels(title, detail))
        .child(
            text(status)
                .flex_shrink(0.0)
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || tone_color(tone())),
        )
        .child(icon(Icon::Forward, IconSize::Sm).text_color(move || theme().muted_foreground))
}

/// A trust entry (an authority, a directory, a sender): what it is, a line
/// about it, and `action` at its end.
pub(crate) fn entry_row(
    title: impl Fn() -> String + 'static,
    detail: impl Fn() -> String + 'static,
    action: impl IntoElement,
) -> View {
    view()
        .flex_row()
        .items_center()
        .gap_3()
        .min_h(control_height())
        .py_1()
        .child(labels(title, detail))
        .child(view().flex_shrink(0.0).child(action))
}

fn labels(title: impl Fn() -> String + 'static, detail: impl Fn() -> String + 'static) -> View {
    view()
        .flex_1()
        .min_w(px(0.0))
        .gap_0p5()
        .child(
            text(title)
                .truncate()
                .text_sm()
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || theme().foreground),
        )
        .child(
            text(detail)
                .truncate()
                .text_xs()
                .text_color(move || theme().muted_foreground),
        )
}

/// One fact about a key: what it is, muted, and its value, which wraps.
pub(crate) fn fact_row(
    label: impl Fn() -> String + 'static,
    value: impl Fn() -> String + 'static,
) -> View {
    view()
        .flex_row()
        .items_start()
        .gap_3()
        .child(
            text(label)
                .w(px(96.0))
                .flex_shrink(0.0)
                .text_sm()
                .text_color(move || theme().muted_foreground),
        )
        .child(
            text(value)
                .flex_1()
                .min_w(px(0.0))
                .text_sm()
                .text_color(move || theme().foreground),
        )
}

/// Text to compare digit by digit or copy whole: a fingerprint, a setup
/// code. Monospaced on a quiet tint, wrapping at its spaces.
pub(crate) fn code_block(value: impl Fn() -> String + 'static) -> View {
    view()
        .self_stretch()
        .px_3()
        .py_2()
        .rounded(small_radius)
        .border(HAIRLINE)
        .border_color(move || theme().border)
        .bg(move || theme().muted)
        .child(
            text(value)
                .font_family("monospace")
                .text_sm()
                .text_color(move || theme().foreground),
        )
}
