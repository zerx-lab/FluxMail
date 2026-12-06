//! What a region shows instead of its content: nothing yet, still arriving,
//! or failed.
//!
//! Static texts (a title, a description, an action's label) are translation
//! keys: the state reads them with [`tr`]. A text that comes from data (what
//! went wrong) is reactive text.

use nsh_base::theme;
use nsh_core::{AccessibilityState, prelude::*};

use super::{
    button::{Variant, button},
    icon::{Icon, IconSize, icon},
    motion::{FAST_MS, RISE_SM, rise_in},
    tokens::PLACEHOLDER_MAX_WIDTH,
};
use crate::i18n::tr;

/// The bordered, centered surface the states share.
fn surface() -> View {
    view()
        .items_center()
        .gap_1()
        .p_6()
        .rounded(move || theme().radius)
        .border_1()
        .border_color(move || theme().border)
}

fn heading(title: &'static str) -> Text {
    text(tr(title))
        .text_sm()
        .font_weight(FontWeight::MEDIUM)
        .text_color(move || theme().foreground)
}

fn body(message: impl IntoReactive<SharedString>) -> Text {
    text(message)
        .text_sm()
        .text_center()
        .text_color(move || theme().muted_foreground)
}

/// A line that says why something is not offered here, in place of it.
pub(crate) fn note(message: impl IntoReactive<SharedString>) -> impl IntoElement {
    text(message)
        .text_sm()
        .text_color(move || theme().muted_foreground)
}

/// A region with nothing in it yet: what it is, and what to do about it
/// (the keys of the two texts).
pub(crate) fn empty_state(title: &'static str, description: &'static str) -> impl IntoElement {
    surface().child(heading(title)).child(body(tr(description)))
}

/// What a pane shows while it has nothing to show: a glyph, a title and
/// what will show up there (both reactive), centered in the pane.
pub(crate) fn pane_placeholder(
    glyph: Icon,
    title: impl IntoReactive<SharedString>,
    hint: impl IntoReactive<SharedString>,
) -> impl IntoElement {
    view()
        .flex_1()
        .items_center()
        .justify_center()
        .gap_3()
        .p_6()
        .child(
            view()
                .p_3()
                .rounded_full()
                .bg(move || theme().secondary)
                .child(icon(glyph, IconSize::Lg).text_color(move || theme().secondary_foreground)),
        )
        .child(
            view()
                .items_center()
                .gap_1()
                .max_w(PLACEHOLDER_MAX_WIDTH)
                .child(
                    text(title)
                        .text_center()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(move || theme().foreground),
                )
                .child(body(hint)),
        )
}

/// A region whose content is on its way (`message` is a key). The text
/// pulses while it waits (not at all with reduced motion); screen readers
/// hear it as busy.
pub(crate) fn loading_state(message: &'static str) -> impl IntoElement {
    let reduced = reduce_motion();
    view()
        .accessibility_state(|| AccessibilityState {
            busy: true,
            ..AccessibilityState::default()
        })
        .child(body(tr(message)).when(!reduced, |message| message.animate_pulse()))
}

/// Keeps the recovery action in place after the notification is dismissed.
pub(crate) fn retry_state(title: &'static str, on_retry: impl Fn() + 'static) -> impl IntoElement {
    surface()
        .gap_3()
        .child(heading(title))
        .child(button(Variant::Outline, tr("common.retry")).on_press(on_retry))
}

/// A region that could not load: what happened (`title`, a key; `detail`,
/// reactive), and the action that may fix it (`action`, a key). The state
/// fades in, rising a few points, rather than popping in.
pub(crate) fn error_state(
    title: &'static str,
    detail: impl IntoReactive<SharedString>,
    action: &'static str,
    on_action: impl Fn() + 'static,
) -> impl IntoElement {
    let entrance = motion().entering(rise_in(RISE_SM, FAST_MS, 0.0));
    surface()
        .bind_motion(&entrance)
        .gap_3()
        .child(
            view()
                .items_center()
                .gap_1()
                .child(heading(title).role(AccessibilityRole::Alert))
                .child(body(detail)),
        )
        .child(button(Variant::Outline, tr(action)).on_press(on_action))
}
