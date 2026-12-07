//! The reading pane: its toolbar of round buttons in capsule groups, the
//! message's envelope, and its plain text in a centered reading column.

use nsh_base::{ButtonElement, button, theme};
use nsh_core::{GlassEffect, LineHeight, prelude::*};

use super::appearance::toolbar_glass;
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

/// The band of commands above the message, at the pane's trailing edge.
/// It stays put while the message scrolls under it.
pub(crate) fn toolbar() -> View {
    view()
        .flex_row()
        .flex_wrap()
        .items_center()
        .justify_end()
        .gap_2()
        .px(GUTTER)
        .pt_3()
        .pb_2()
}

/// A capsule holding related round buttons, its corners concentric with
/// theirs: Liquid Glass on macOS ([`toolbar_glass`]), a quiet fill
/// elsewhere.
pub(crate) fn toolbar_group() -> View {
    let glass = toolbar_glass();
    view()
        .flex_row()
        .items_center()
        .gap_0p5()
        .p(GROUP_INSET)
        .rounded_full()
        .when(glass == GlassEffect::None, |group| {
            group.bg(move || theme().foreground.opacity(0.05))
        })
        .when(glass != GlassEffect::None, |group| {
            group.child(
                view()
                    .absolute()
                    .inset_0()
                    .rounded_full()
                    .glass_effect(glass),
            )
        })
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
            .pt_2()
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
                .font_weight(FontWeight::SEMIBOLD)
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
                        .gap_0p5()
                        .child(
                            view()
                                .flex_row()
                                .items_center()
                                .gap_3()
                                .child(
                                    text(sender)
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .truncate()
                                        .text_sm()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .selectable(true)
                                        .text_color(move || theme().card_foreground),
                                )
                                .child(date.map(|date| {
                                    text(date)
                                        .flex_shrink(0.0)
                                        .text_xs()
                                        .tabular_nums()
                                        .text_color(move || theme().muted_foreground)
                                })),
                        )
                        .child(address.map(|address| {
                            text(address)
                                .truncate()
                                .text_xs()
                                .selectable(true)
                                .text_color(move || theme().muted_foreground)
                        }))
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
