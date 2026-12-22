//! Looks only the account tools need: the code a person types on another
//! device, a DNS record to copy, and the dot that carries an account's color.

use nsh_base::theme;
use nsh_core::prelude::*;

use super::{
    button::{ButtonSize, CopyFeedback, CopyState, copy_button},
    field::caption,
    icon::{Icon, IconSize, icon},
    tokens::{HAIRLINE, SWATCH_SIZE},
};
use crate::i18n::tr;

/// A dot of an account's color. The account's name says the same to screen
/// readers, so the dot is hidden from them.
pub(crate) fn color_dot(color: AdaptiveColor) -> impl IntoElement {
    view()
        .w(SWATCH_SIZE)
        .h(SWATCH_SIZE)
        .flex_shrink(0.0)
        .rounded_full()
        .bg(color)
        .accessibility_elements_hidden(true)
}

/// Copies `value`, showing how it went in `feedback` under `target`.
pub(crate) fn copy_value<T: Copy + PartialEq + 'static>(
    size: ButtonSize,
    label: &'static str,
    value: SharedString,
    feedback: CopyFeedback<T>,
    target: T,
) -> impl IntoElement {
    copy_button(size, tr(label), move || feedback.state(target)).on_press(move || {
        let done = feedback.begin(target);
        let value = value.to_string();
        spawn(async move {
            done(CopyState::from_clipboard_write(
                set_clipboard_text(value).await,
            ));
        });
    })
}

/// A code to type on another device: large, evenly spaced, and read out
/// letter by letter.
pub(crate) fn device_code(code: SharedString) -> impl IntoElement {
    let spelled = code.chars().map(String::from).collect::<Vec<_>>().join(" ");
    view()
        .accessible(true)
        .label(SharedString::from(spelled))
        .w_full()
        .items_center()
        .py_5()
        .px_4()
        .rounded(move || theme().radius)
        .border(HAIRLINE)
        .border_color(move || theme().border)
        .bg(move || theme().muted)
        .child(
            text(code)
                .font_family("monospace")
                .text_3xl()
                .font_weight(FontWeight::SEMIBOLD)
                .text_center()
                .text_color(move || theme().foreground),
        )
}

/// What checking a record found (`message` is a key): whether it is in place
/// or still needs the person.
pub(crate) fn record_status(in_place: bool, message: &'static str) -> impl IntoElement {
    let (glyph, tone): (_, fn() -> AdaptiveColor) = if in_place {
        (Icon::ShieldCheck, || theme().primary)
    } else {
        (Icon::ShieldAlert, || theme().muted_foreground)
    };
    view()
        .flex_row()
        .items_start()
        .gap_2()
        .child(
            icon(glyph, IconSize::Sm)
                .mt_0p5()
                .flex_shrink(0.0)
                .text_color(tone),
        )
        .child(
            text(tr(message))
                .flex_1()
                .min_w(px(0.0))
                .text_sm()
                .text_color(move || theme().foreground),
        )
}

/// A value to paste somewhere else, exactly as it is: its name, the value in
/// a fixed-width font, and the button that copies it.
pub(crate) fn record_field(
    label: &'static str,
    value: SharedString,
    copy: impl IntoElement,
) -> impl IntoElement {
    view()
        .gap_1()
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .gap_2()
                .child(caption(tr(label)))
                .child(copy),
        )
        .child(
            view()
                .p_3()
                .rounded(move || theme().radius)
                .border(HAIRLINE)
                .border_color(move || theme().border)
                .bg(move || theme().muted)
                .child(
                    text(value)
                        .font_family("monospace")
                        .text_xs()
                        .text_color(move || theme().foreground),
                ),
        )
}
