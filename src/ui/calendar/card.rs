//! What opens at an event or a day: the event's card, the list of a day's
//! events, and the small form of a new event. One popover holds them, so
//! only one is open at a time.

use std::rc::Rc;

use chrono::{NaiveTime, Timelike};
use nsh_base::{
    ButtonElement, HourCycle, OpenChangeReason, PopoverEvent, TimeFieldSegmentEntry, TimeOfDay,
    TimePrecision, input, popover as base_popover, theme, time_field,
};
use nsh_core::{
    element::{ElementTarget, StyleRefinement},
    prelude::*,
};

use super::event::{EventLook, EventText, event_row};
use crate::{
    i18n::tr,
    ui::{
        button::{ButtonSize, Variant, sized_button, sized_icon_button},
        date_time::time_segment,
        glass::{Edge, Host, Weight, material},
        icon::{Icon, IconSize, icon},
        motion::{ENTER_SCALE, INSTANT_MS, popup_motion},
        tokens::{HAIRLINE, RING_WIDTH, control_height, small_radius, surface_radius},
        tooltip::tip,
    },
};

/// The card's width, and the most of the window's height it takes before it
/// scrolls.
const CARD_WIDTH: Points = px(336.0);
const CARD_HEIGHT: Points = px(420.0);

/// The room beside a card's icons, so every row's text shares one edge.
const ICON_SLOT: Points = px(16.0);

/// Where a card goes beside what it is for: at its side, or under it where
/// it is too wide for a side.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CardPlace {
    Beside,
    Below,
}

/// How a card shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CardStage {
    Open,
    /// It goes from where it was: its anchor stays until it is gone.
    Leaving,
    /// Its anchor went, and a popup without one lands in the window's
    /// corner: nothing of it shows.
    Lost,
}

/// The popover of the calendar's cards, at `anchor` while `stage` says it is
/// open. A press outside or Escape asks `on_dismiss` to close it, told
/// whether it was a press outside; `on_gone` hears that its exit is over.
pub(crate) fn card_popover(
    stage: impl Fn() -> CardStage + Copy + 'static,
    anchor: impl Fn() -> Option<ElementTarget> + 'static,
    place: impl Fn() -> CardPlace + Copy + 'static,
    on_dismiss: impl Fn(bool) + 'static,
    on_open: impl Fn() + 'static,
    on_gone: impl Fn() + 'static,
    content: impl IntoElement + 'static,
) -> impl IntoElement {
    let reduced = reduce_motion();
    let below = move || place() == CardPlace::Below;
    let away = |s: StyleRefinement| s.opacity(0.0).scale(ENTER_SCALE).origin_top();
    let material = material(Host::Popup);
    base_popover()
        .open(move || Some(stage() == CardStage::Open))
        .anchor(anchor)
        .placement(move || {
            if below() {
                Placement::Bottom
            } else {
                Placement::Right
            }
        })
        .align(Align::Start)
        .offset(px(8.0))
        .margin(px(12.0))
        .on_open(on_open)
        .on_close(on_gone)
        .on_open_change(move |event: &PopoverEvent| {
            if let PopoverEvent::OpenChange(false, reason) = event {
                on_dismiss(*reason == OpenChangeReason::PressOutside);
            }
        })
        .popup_macos(move || material.popup_macos())
        .popup_windows(move || material.popup_windows())
        .popup_style(move |s: StyleRefinement| {
            let s = s
                .w(move || px((window().width.0 - 24.0).clamp(0.0, CARD_WIDTH.0)))
                .max_h(move || px((window().height.0 - 24.0).clamp(0.0, CARD_HEIGHT.0)))
                .overflow_hidden()
                .rounded(surface_radius)
                .border_curve(BorderCurve::Continuous)
                .style_when(move || stage() == CardStage::Lost, |s| s.invisible());
            popup_motion(
                material.raise(s, Weight::Panel, Edge::All, || theme().popover),
                reduced,
            )
        })
        .popup_starting_style(away)
        .popup_ending_style(away)
        .child(content)
}

/// The top of a card: its calendar's `color`, the event's title and the
/// `actions` at the end.
pub(crate) fn card_heading(
    color: impl Fn() -> AdaptiveColor + 'static,
    title: impl Fn() -> String + 'static,
    actions: impl IntoElement,
) -> impl IntoElement {
    view()
        .flex_row()
        .items_start()
        .gap_2()
        .ps_4()
        .pe_2()
        .pt_3()
        .child(
            view()
                .w(ICON_SLOT)
                .h(px(24.0))
                .items_center()
                .justify_center()
                .flex_shrink(0.0)
                .child(view().w(px(12.0)).h(px(12.0)).rounded(px(4.0)).bg(color)),
        )
        .child(
            text(title)
                .role(AccessibilityRole::Header)
                .flex_1()
                .min_w(px(0.0))
                .number_of_lines(3)
                .text_base()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(move || theme().popover_foreground),
        )
        .child(view().flex_row().gap_0p5().flex_shrink(0.0).child(actions))
}

/// A command at the top of a card: `glyph` alone, named by the translation
/// of `name`, whose tooltip says the key that runs it too.
pub(crate) fn card_action(
    glyph: Icon,
    name: &'static str,
    keys: Option<&'static str>,
) -> ButtonElement {
    sized_icon_button(ButtonSize::Sm, glyph, tr(name)).when(is_desktop(), |button| {
        button.tooltip(tip(
            move || match keys {
                Some(keys) => format!("{}  {}", nsh_core::t!(name), key_label(keys)),
                None => nsh_core::t!(name),
            },
            Placement::Top,
        ))
    })
}

/// The scrolling body of a card, its rows under one another.
pub(crate) fn card_body(rows: impl IntoElement) -> impl IntoElement {
    scroll()
        .flex_shrink(1.0)
        .min_h(px(0.0))
        .child(view().gap_2p5().px_4().pt_2().pb_4().child(rows))
}

/// A fact of an event: `glyph` at its edge, what it says beside it.
pub(crate) fn card_row(glyph: Icon, content: impl IntoElement) -> impl IntoElement {
    view()
        .flex_row()
        .items_start()
        .gap_2p5()
        .child(
            view()
                .w(ICON_SLOT)
                .h(px(20.0))
                .items_center()
                .justify_center()
                .flex_shrink(0.0)
                .child(icon(glyph, IconSize::Sm).text_color(move || theme().muted_foreground)),
        )
        .child(view().flex_1().min_w(px(0.0)).gap_0p5().child(content))
}

/// The main line of a [`card_row`].
pub(crate) fn card_text(value: impl IntoReactive<SharedString>) -> Text {
    text(value)
        .text_sm()
        .text_color(move || theme().popover_foreground)
}

/// A line under the main one of a [`card_row`].
pub(crate) fn card_detail(value: impl IntoReactive<SharedString>) -> Text {
    text(value)
        .text_xs()
        .text_color(move || theme().muted_foreground)
}

/// Someone an event is with: who, and how they answered. Screen readers
/// hear both as `spoken`.
pub(crate) fn card_person(
    name: String,
    status: Option<String>,
    spoken: String,
) -> impl IntoElement {
    view()
        .flex_row()
        .items_center()
        .gap_2()
        .accessible(true)
        .label(SharedString::from(spoken))
        .child(
            text(name)
                .flex_1()
                .min_w(px(0.0))
                .truncate()
                .text_sm()
                .text_color(move || theme().popover_foreground),
        )
        .child(status.map(|status| {
            text(status)
                .flex_shrink(0.0)
                .text_xs()
                .text_color(move || theme().muted_foreground)
        }))
}

/// An answer to an invitation at a card's foot, sharing its width with the
/// others; the one `given` (tracked) stays tinted.
pub(crate) fn card_answer(
    label: &'static str,
    given: impl Fn() -> bool + Copy + 'static,
) -> ButtonElement {
    sized_button(Variant::Outline, ButtonSize::Sm, tr(label))
        .flex_1()
        .selected(given)
        .style_when(given, |s| {
            s.bg(move || theme().primary.opacity(0.12))
                .border_color(move || theme().primary)
        })
}

/// What sits at the foot of a card, under a hairline.
pub(crate) fn card_footer(content: impl IntoElement) -> impl IntoElement {
    view()
        .flex_row()
        .items_center()
        .gap_2()
        .px_3()
        .py_2p5()
        .border_t(HAIRLINE)
        .border_color(move || theme().border)
        .bg(move || theme().muted.opacity(0.4))
        .child(content)
}

/// A list of a day's events: the `title` of the day over the events, with
/// an `action` at its end.
pub(crate) fn day_card(
    title: impl Fn() -> String + 'static,
    action: impl IntoElement,
    events: impl IntoElement,
) -> impl IntoElement {
    view()
        .flex_shrink(1.0)
        .min_h(px(0.0))
        .child(
            view()
                .flex_row()
                .items_center()
                .gap_2()
                .ps_4()
                .pe_2()
                .py_2()
                .border_b(HAIRLINE)
                .border_color(move || theme().border)
                .child(
                    text(title)
                        .role(AccessibilityRole::Header)
                        .flex_1()
                        .min_w(px(0.0))
                        .truncate()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(move || theme().popover_foreground),
                )
                .child(action),
        )
        .child(
            scroll()
                .flex_shrink(1.0)
                .min_h(px(0.0))
                .child(view().p_1().gap(HAIRLINE).child(events)),
        )
}

/// A row of a [`day_card`].
pub(crate) fn day_card_event(
    event: Memo<EventText>,
    look: impl Fn() -> EventLook + Copy + 'static,
) -> View {
    event_row(event, look)
}

/// A single line where the title of a new event is typed, named by the
/// translation of `label`: large, with no frame, as it is the card's title.
pub(crate) fn title_input(
    label: &'static str,
    placeholder: &'static str,
    value: Signal<String>,
    disabled: impl Fn() -> bool + Copy + 'static,
    on_submit: impl Fn() + 'static,
) -> impl IntoElement {
    input()
        .label(tr(label))
        .auto_focus(is_desktop())
        .readonly(disabled)
        .value(move || value.get())
        .placeholder(move || nsh_core::t!(placeholder))
        .on_change(move |next: &str| {
            if !untracked(disabled) {
                value.set(next.to_owned());
            }
        })
        .on_submit(move |_: &str| on_submit())
        .min_h(control_height())
        .px_2()
        .text_base()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(move || theme().popover_foreground)
        .placeholder_color(move || nsh_core::prelude::color(theme().muted_foreground))
        .rounded(small_radius)
        .bg(move || theme().muted.opacity(0.6))
        .transition_colors()
        .duration(INSTANT_MS)
        .focus_visible(|s| {
            s.ring(RING_WIDTH)
                .ring_color(move || theme().ring)
                .bg(move || theme().popover)
        })
}

/// A time of day in a small form, named by the translation of `label`:
/// minutes of the day, changed by typing or the arrows.
pub(crate) fn time_input(
    label: &'static str,
    minute: impl Fn() -> u16 + 'static,
    disabled: impl Fn() -> bool + 'static,
    on_change: impl Fn(u16) + 'static,
) -> impl IntoElement {
    let on_change: Rc<dyn Fn(u16)> = Rc::new(on_change);
    let hour_cycle = if locale_settings().hour_cycle.twelve_hour() {
        HourCycle::H12
    } else {
        HourCycle::H23
    };
    let at = move || {
        let minute = u32::from(minute()) % (24 * 60);
        TimeOfDay(NaiveTime::from_hms_opt(minute / 60, minute % 60, 0).unwrap_or(NaiveTime::MIN))
    };
    time_field()
        .accessibility_label(move || Some(SharedString::from(nsh_core::t!(label))))
        .value(move || Some(at()))
        .precision(TimePrecision::Minute)
        .hour_cycle(hour_cycle)
        .disabled(disabled)
        .on_change(move |time: &TimeOfDay| {
            let minute = time.0.hour() * 60 + time.0.minute();
            if let Ok(minute) = u16::try_from(minute) {
                on_change(minute);
            }
        })
        .flex_row()
        .items_center()
        .h(control_height())
        .px_2()
        .rounded(small_radius)
        .border(HAIRLINE)
        .border_color(move || theme().input)
        .bg(move || theme().card)
        .segment_class("text-sm tabular-nums px-0.5 rounded-sm focus:bg-accent")
        .render_segment(|entry: &TimeFieldSegmentEntry| time_segment(entry))
        .separator_class("text-sm text-muted-foreground")
}

/// The form of a new event on a card: `fields` over its actions.
pub(crate) fn quick_form(fields: impl IntoElement, footer: impl IntoElement) -> impl IntoElement {
    view()
        .child(view().gap_2p5().px_3().pt_3().pb_3().child(fields))
        .child(card_footer(footer))
}

/// A row of a [`quick_form`]: `label` at its start, `control` at its end.
pub(crate) fn quick_row(label: impl Fn() -> String + 'static, control: impl IntoElement) -> View {
    view()
        .flex_row()
        .items_center()
        .justify_between()
        .gap_3()
        .px_2()
        .min_h(control_height())
        .child(
            text(label)
                .flex_shrink(1.0)
                .min_w(px(0.0))
                .truncate()
                .text_sm()
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || theme().popover_foreground),
        )
        .child(control)
}

/// The actions at the end of a [`quick_form`]: a quiet `more` at its start,
/// the primary one at its end.
pub(crate) fn quick_actions(more: ButtonElement, save: ButtonElement) -> impl IntoElement {
    view()
        .flex_1()
        .flex_row()
        .items_center()
        .justify_between()
        .gap_2()
        .child(more)
        .child(save)
}

/// The primary button of a [`quick_form`].
pub(crate) fn quick_save(label: &'static str) -> ButtonElement {
    sized_button(Variant::Primary, ButtonSize::Sm, tr(label))
}
