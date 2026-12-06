//! The reading pane's toolbar and plain-text message presentation.

use jiff::Timestamp;
use nsh_base::theme;
use nsh_core::prelude::*;

use super::{
    button::ButtonSize,
    icon::Icon,
    menu::menu_trigger,
    page::reading_column,
    tokens::{GUTTER, HAIRLINE},
    tooltip::tip,
};
use crate::i18n::tr;

/// A quiet band of commands that stays visible while the message scrolls.
pub(crate) fn toolbar() -> View {
    view()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap_1()
        .px(GUTTER)
        .py_2()
        .border_b(HAIRLINE)
        .border_color(move || theme().border)
}

pub(crate) fn actions_trigger() -> View {
    let name = tr("mail.reader.actions");
    menu_trigger(ButtonSize::Md, Icon::More, name).when(is_desktop(), |trigger| {
        trigger.tooltip(tip(name, Placement::Bottom))
    })
}

/// One scroll owner holds the envelope and body. The toolbar stays outside it.
pub(crate) fn message(envelope: impl IntoElement, body: impl IntoElement) -> impl IntoElement {
    reading_column(
        view()
            .gap_4()
            .child(envelope)
            .child(view().h(HAIRLINE).bg(move || theme().border))
            .child(body),
    )
}

pub(crate) fn envelope(
    subject: impl IntoReactive<SharedString>,
    fields: impl IntoElement,
) -> impl IntoElement {
    view()
        .gap_3()
        .child(
            text(subject)
                .text_xl()
                .font_weight(FontWeight::SEMIBOLD)
                .role(AccessibilityRole::Header)
                .selectable(true)
                .text_color(move || theme().card_foreground),
        )
        .child(fields)
}

pub(crate) fn envelope_field(
    name: &'static str,
    value: impl IntoReactive<SharedString>,
) -> impl IntoElement {
    view()
        .flex_row()
        .gap_2()
        .child(
            text(tr(name))
                .flex_shrink(0.0)
                .text_sm()
                .text_color(move || theme().muted_foreground),
        )
        .child(
            text(value)
                .flex_1()
                .min_w(px(0.0))
                .text_sm()
                .selectable(true)
                .text_color(move || theme().card_foreground),
        )
}

pub(crate) fn message_date(seconds: i64) -> Option<SharedString> {
    Timestamp::from_second(seconds)
        .ok()
        .map(|timestamp| timestamp.strftime("%Y-%m-%d %H:%M %Z").to_string().into())
}

/// MIME text is passed straight to the native text element, with no markup or
/// automatic links. Make the whole body selectable and leave line breaks intact.
pub(crate) fn plain_text(value: SharedString) -> impl IntoElement {
    text(value)
        .text_base()
        .selectable(true)
        .text_color(move || theme().card_foreground)
}
