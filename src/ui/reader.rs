//! The reading pane: its toolbar of round buttons in capsule groups, the
//! message's envelope, and its plain text in a centered reading column.

use nsh_base::{ButtonElement, button, input, theme};
use nsh_core::{LineHeight, prelude::*};

use super::{
    avatar::sender_avatar,
    button::ButtonSize,
    icon::{Icon, IconSize, icon},
    menu::menu_trigger,
    motion::{FAST_MS, PRESS_SCALE_ICON, RISE_SM, SOFT_SETTLE, rise_in, swap_in},
    tokens::{
        DISABLED_OPACITY, GROUP_BUTTON, GROUP_INSET, GUTTER, HAIRLINE, READING_MAX_WIDTH,
        RING_WIDTH,
    },
    tooltip::tip,
};
use crate::i18n::tr;

/// The band of commands at the top of the reading card, separated from the
/// scrolling message by a crisp hairline. Leading groups sit on the left,
/// trailing actions on the right.
pub(crate) fn toolbar(leading: impl IntoElement, trailing: impl IntoElement) -> View {
    view()
        .flex_row()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap_2()
        .px(GUTTER)
        .py_2p5()
        .border_b(HAIRLINE)
        .border_color(move || theme().border)
        .child(
            view()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(leading),
        )
        .child(view().flex_row().items_center().gap_2().child(trailing))
}

/// A capsule holding related round buttons, with a crisp hairline border
/// and subtle elevation.
pub(crate) fn toolbar_group() -> View {
    view()
        .flex_row()
        .items_center()
        .gap_0p5()
        .p(GROUP_INSET)
        .rounded_full()
        .bg(move || theme().card)
        .border(HAIRLINE)
        .border_color(move || theme().border)
        .shadow_xs()
}

/// A round button of a toolbar group showing `glyph` (tracked: a toggle's
/// glyph follows its state, the new one growing in), named `name` for
/// screen readers and its tooltip.
pub(crate) fn toolbar_button(
    glyph: impl Fn() -> (Icon, Option<AdaptiveColor>) + 'static,
    name: impl Fn() -> String + Copy + 'static,
) -> ButtonElement {
    let [x1, y1, x2, y2] = SOFT_SETTLE;
    let reduced = reduce_motion();
    button()
        .items_center()
        .justify_center()
        .size(GROUP_BUTTON)
        .rounded_full()
        .accessibility_label(move || Some(SharedString::from(name())))
        .hover(|s| s.bg(move || theme().foreground.opacity(0.08)))
        .active(|s| s.bg(move || theme().foreground.opacity(0.12)))
        .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring))
        .disabled_style(|s| s.opacity(DISABLED_OPACITY))
        .when(!reduced, |button| {
            button
                .transition()
                .duration(FAST_MS)
                .ease_bezier(x1, y1, x2, y2)
                .active(|s| s.scale(PRESS_SCALE_ICON))
        })
        .when(is_desktop(), |button| {
            button.tooltip(tip(name, Placement::Bottom))
        })
        .child(dynamic(move || {
            let (glyph, tint) = glyph();
            let entrance = motion().entering(swap_in());
            view().bind_motion(&entrance).child(
                icon(glyph, IconSize::Md)
                    .text_color(move || tint.unwrap_or_else(|| theme().foreground)),
            )
        }))
}

/// The round trigger of the message's other actions, at a toolbar
/// group's size.
pub(crate) fn actions_trigger() -> View {
    let name = tr("mail.reader.actions");
    menu_trigger(ButtonSize::Sm, Icon::More, name)
        .rounded_full()
        .when(is_desktop(), |trigger| {
            trigger.tooltip(tip(name, Placement::Bottom))
        })
}

/// One scroll owner holds the envelope and body, centered as wide as
/// reading stays comfortable. Both rise in as a message opens. The toolbar
/// stays outside it.
pub(crate) fn message(envelope: impl IntoElement, body: impl IntoElement) -> impl IntoElement {
    let entrance = motion().entering(rise_in(RISE_SM, FAST_MS, 0.0));
    scroll().flex_1().child(
        view()
            .w_full()
            .max_w(READING_MAX_WIDTH)
            .self_center()
            .gap_5()
            .px_8()
            .pt_6()
            .pb_safe_area_plus(px(32.0))
            .bind_motion(&entrance)
            .child(envelope)
            .child(view().h(HAIRLINE).bg(move || theme().border))
            .child(body),
    )
}

/// The envelope: the subject large on top, then the sender's avatar, name
/// and address with the date at the line's end, and the other `fields`
/// (recipients) under them.
pub(crate) fn envelope(
    subject: impl IntoReactive<SharedString>,
    sender: SharedString,
    address: Option<SharedString>,
    date: Option<SharedString>,
    fields: impl IntoElement,
) -> impl IntoElement {
    let initials = sender.clone();
    view()
        .gap_4()
        .child(
            text(subject)
                .text_2xl()
                .font_weight(FontWeight::BOLD)
                .role(AccessibilityRole::Header)
                .selectable(true)
                .text_color(move || theme().card_foreground),
        )
        .child(
            view()
                .flex_row()
                .items_start()
                .gap_3()
                .child(sender_avatar(move || initials.to_string()))
                .child(
                    view()
                        .flex_1()
                        .min_w(px(0.0))
                        .gap_1()
                        .child(
                            view()
                                .flex_row()
                                .items_center()
                                .gap_2()
                                .child(
                                    view()
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .flex_row()
                                        .flex_wrap()
                                        .items_center()
                                        .gap_2()
                                        .child(
                                            text(sender)
                                                .truncate()
                                                .text_sm()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .selectable(true)
                                                .text_color(move || theme().card_foreground),
                                        )
                                        .child(address.map(|address| {
                                            view()
                                                .px_2()
                                                .py_0p5()
                                                .rounded_full()
                                                .bg(move || {
                                                    theme().color("pill").unwrap_or(theme().muted)
                                                })
                                                .child(
                                                    text(address)
                                                        .truncate()
                                                        .text_xs()
                                                        .selectable(true)
                                                        .text_color(move || {
                                                            theme().muted_foreground
                                                        }),
                                                )
                                        })),
                                )
                                .child(date.map(|date| {
                                    text(date)
                                        .flex_shrink(0.0)
                                        .text_xs()
                                        .tabular_nums()
                                        .text_color(move || theme().muted_foreground)
                                })),
                        )
                        .child(fields),
                ),
        )
}

/// A line of the envelope: what it is (`name`, a key) and who.
pub(crate) fn envelope_field(name: &'static str, value: SharedString) -> impl IntoElement {
    view()
        .flex_row()
        .gap_1p5()
        .child(
            text(tr(name))
                .flex_shrink(0.0)
                .text_xs()
                .text_color(move || theme().muted_foreground),
        )
        .child(
            text(value)
                .flex_1()
                .min_w(px(0.0))
                .text_xs()
                .selectable(true)
                .text_color(move || theme().card_foreground),
        )
}

/// MIME text is passed straight to the native text element, with no markup or
/// automatic links. Make the whole body selectable and leave line breaks intact.
pub(crate) fn plain_text(value: SharedString) -> impl IntoElement {
    text(value)
        .text_base()
        .line_height(LineHeight::Multiple(1.6))
        .selectable(true)
        .text_color(move || theme().card_foreground)
}

/// Floating pill reply input pinned to the bottom of the reading card.
pub(crate) fn quick_reply_bar(
    draft: Signal<String>,
    on_submit: impl Fn() + Copy + 'static,
) -> impl IntoElement {
    let reduced = reduce_motion();
    let [x1, y1, x2, y2] = SOFT_SETTLE;
    let submit_btn = button()
        .size(px(32.0))
        .flex_shrink(0.0)
        .items_center()
        .justify_center()
        .rounded_full()
        .bg(move || theme().foreground)
        .hover(|s| s.bg(move || theme().foreground.opacity(0.85)))
        .active(|s| s.bg(move || theme().foreground.opacity(0.75)))
        .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring))
        .accessibility_label(move || {
            Some(SharedString::from(nsh_core::t!("mail.reader.send_reply")))
        })
        .when(!reduced, |btn| {
            btn.transition()
                .duration(FAST_MS)
                .ease_bezier(x1, y1, x2, y2)
                .active(|s| s.scale(PRESS_SCALE_ICON))
        })
        .on_press(on_submit)
        .child(icon(Icon::ArrowRight, IconSize::Md).text_color(move || theme().background));
    view().px(GUTTER).pb_3().pt_2().child(
        view()
            .w_full()
            .max_w(READING_MAX_WIDTH)
            .self_center()
            .flex_row()
            .items_center()
            .gap_2()
            .ps_4()
            .pe_1p5()
            .py_1p5()
            .rounded_full()
            .bg(move || theme().card)
            .border(HAIRLINE)
            .border_color(move || theme().border)
            .shadow_sm()
            .child(icon(Icon::Reply, IconSize::Sm).text_color(move || theme().muted_foreground))
            .child(
                input()
                    .label(tr("mail.reader.quick_reply"))
                    .flex_1()
                    .min_w(px(0.0))
                    .value(move || draft.get())
                    .placeholder(tr("mail.reader.quick_reply"))
                    .on_change(move |next: &str| draft.set(next.to_owned()))
                    .on_submit(move |_: &str| on_submit())
                    .text_sm()
                    .text_color(move || theme().foreground)
                    .placeholder_color(move || color(theme().muted_foreground)),
            )
            .child(submit_btn),
    )
}
