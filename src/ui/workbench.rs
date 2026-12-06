//! The workbench's chrome on the desktops, after VS Code's: a title bar
//! holding the mailbox sidebar toggle, the strip of open tabs and the
//! search, an activity bar of places down the window's start edge, and a
//! status bar along its foot. All three are the window's chrome: the
//! sidebar's color over the glass, a hairline where they meet the content.

use std::hash::Hash;

use nsh_base::{tab, tabs, theme, title_bar};
use nsh_core::{
    element::{LayoutAnimation, LayoutCurve, LayoutTransition, StyleRefinement, animate_layout},
    geometry::Axis,
    prelude::*,
};

use super::{
    button::{ButtonSize, sized_icon_button},
    icon::{Icon, IconSize, icon},
    motion::{BASE_MS, FAST_MS, SOFT_SETTLE, fade_in, settle},
    tokens::{
        ACTIVITY_BAR_WIDTH, ACTIVITY_ITEM, HAIRLINE, RING_WIDTH, SEARCH_MAX_WIDTH,
        STATUS_BAR_HEIGHT, TAB_HEIGHT, TAB_MAX_WIDTH, TITLE_BAR_HEIGHT, small_radius,
    },
    tooltip::tip,
};
use crate::i18n::tr;

/// The window's title bar. Reserve a slot for the mailbox sidebar toggle
/// after the system's window buttons so switching pages leaves the tabs
/// aligned. Gaps and unused space drag the window. Keep the bar in full
/// screen too: the tabs live here.
pub(crate) fn titlebar(
    leading: impl IntoElement,
    start: impl IntoElement,
    end: impl IntoElement,
) -> impl IntoElement {
    view()
        .bg(move || theme().card)
        .border_b(HAIRLINE)
        .border_color(move || theme().border)
        .child(
            title_bar()
                .min_h(TITLE_BAR_HEIGHT)
                .gap_3()
                .child(
                    view()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .ps_2()
                        .child(
                            view()
                                .size(ButtonSize::Sm.height())
                                .flex_shrink(0.0)
                                .child(leading),
                        )
                        .child(start),
                )
                .child(
                    view()
                        .flex_1()
                        .max_w(SEARCH_MAX_WIDTH)
                        .flex_row()
                        .items_center()
                        .justify_end()
                        .pe_2()
                        .child(end),
                ),
        )
}

/// The mailbox sidebar's disclosure stays mounted while the dock opens
/// and closes. Its label and tooltip name the next action.
pub(crate) fn sidebar_toggle(
    open: impl Fn() -> bool + Copy + 'static,
    toggle: impl Fn() + 'static,
) -> impl IntoElement {
    let label = move || {
        tr(if open() {
            "mail.hide_sidebar"
        } else {
            "mail.show_sidebar"
        })()
    };
    sized_icon_button(ButtonSize::Sm, Icon::PanelLeft, label)
        .expanded(move || Some(open()))
        .tooltip(tip(label, Placement::Bottom))
        .on_press(move || {
            if !reduce_motion() {
                animate_layout(LayoutAnimation::all(LayoutTransition::new(
                    LayoutCurve::Bezier(SOFT_SETTLE),
                    BASE_MS,
                )));
            }
            toggle();
        })
}

/// A tab of the strip: its value, glyph, label (a key) and whether the
/// person can close it.
#[derive(Clone, PartialEq)]
pub(crate) struct StripTab<T> {
    pub(crate) value: T,
    pub(crate) glyph: Icon,
    pub(crate) label: &'static str,
    pub(crate) closable: bool,
}

/// The strip of open tabs (`items`, tracked), named by the translation of
/// `name`. One Tab stop, the arrows move between tabs and show the one they
/// reach; one selection fill slides to the tab shown. A closable tab has
/// its close button inside its end (named "Close <tab>"); `on_close` gets
/// its value. A tab that opens fades in.
pub(crate) fn tab_strip<T: Copy + Eq + Hash + 'static>(
    name: &'static str,
    items: impl Fn() -> Vec<StripTab<T>> + 'static,
    selected: impl Fn() -> T + Copy + 'static,
    on_select: impl Fn(T) + Copy + 'static,
    on_close: impl Fn(T) + Copy + 'static,
) -> impl IntoElement {
    let reduced = reduce_motion();
    let strip = each(
        items,
        |item: &StripTab<T>| item.value,
        move |item, _| {
            let StripTab {
                value,
                glyph,
                label,
                closable,
            } = item.get_untracked();
            let current = move || selected() == value;
            let entrance = motion().entering(fade_in(FAST_MS));
            let tab = tab()
                .selected(current)
                .on_press(move |_: &()| on_select(value))
                .flex_row()
                .items_center()
                .gap_2()
                .min_h(TAB_HEIGHT)
                .max_w(TAB_MAX_WIDTH)
                .ps_3()
                .rounded(small_radius)
                .hover(|s| s.bg(move || theme().sidebar_accent.opacity(0.5)))
                .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring))
                .child(icon(glyph, IconSize::Sm).text_color(move || {
                    if current() {
                        theme().foreground
                    } else {
                        theme().muted_foreground
                    }
                }))
                .child(
                    text(tr(label))
                        .truncate()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(move || {
                            if current() {
                                theme().foreground
                            } else {
                                theme().muted_foreground
                            }
                        }),
                );
            let tab = if closable { tab.pe_7() } else { tab.pe_3() };
            view()
                .bind_motion(&entrance)
                .child(settle(tab, reduced))
                .child(closable.then(|| {
                    view()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .right_1()
                        .justify_center()
                        .child(
                            sized_icon_button(ButtonSize::Xs, Icon::Close, move || {
                                nsh_core::t!("tabs.close", name = nsh_core::t!(label))
                            })
                            .on_press(move || on_close(value)),
                        )
                }))
        },
    );
    tabs()
        .orientation(Axis::Horizontal)
        .accessibility_label(move || Some(SharedString::from(nsh_core::t!(name))))
        .flex_row()
        .items_center()
        .gap_1()
        .indicator_style(|s: StyleRefinement| {
            s.top(px(0.0))
                .bottom(px(0.0))
                .rounded(small_radius)
                .bg(move || theme().background)
                .shadow_sm()
        })
        .child(strip)
}

/// A place of the activity bar: its value, glyph and name (a key).
pub(crate) struct Activity<T> {
    value: T,
    glyph: Icon,
    label: &'static str,
}

pub(crate) fn activity<T>(value: T, glyph: Icon, label: &'static str) -> Activity<T> {
    Activity {
        value,
        glyph,
        label,
    }
}

/// The activity bar: `top` places from the window's top, `bottom` ones at
/// its foot, exactly one of them current (`selected`), named by the
/// translation of `name`. One Tab stop, the arrows move along the bar; one
/// selection fill slides to the current place. Each place is an icon,
/// named for screen readers and in a tooltip.
pub(crate) fn activity_bar<T: Copy + PartialEq + 'static>(
    name: &'static str,
    top: Vec<Activity<T>>,
    bottom: Vec<Activity<T>>,
    selected: impl Fn() -> T + Copy + 'static,
    on_select: impl Fn(T) + Copy + 'static,
) -> impl IntoElement {
    let reduced = reduce_motion();
    let place = move |Activity {
                          value,
                          glyph,
                          label,
                      }: Activity<T>| {
        let current = move || selected() == value;
        settle(
            tab()
                .selected(current)
                .on_press(move |_: &()| on_select(value))
                .accessibility_label(move || Some(SharedString::from(nsh_core::t!(label))))
                .tooltip(tip(tr(label), Placement::Right))
                .size(ACTIVITY_ITEM)
                .items_center()
                .justify_center()
                .rounded(move || theme().radius)
                .hover(|s| s.bg(move || theme().sidebar_accent.opacity(0.5)))
                .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring)),
            reduced,
        )
        .child(icon(glyph, IconSize::Nav).text_color(move || {
            if current() {
                theme().sidebar_primary
            } else {
                theme().muted_foreground
            }
        }))
        .into_element()
    };
    view()
        .w(ACTIVITY_BAR_WIDTH)
        .items_center()
        .py_2()
        .bg(move || theme().card)
        .border_r(HAIRLINE)
        .border_color(move || theme().border)
        .child(
            tabs()
                .orientation(Axis::Vertical)
                .accessibility_label(move || Some(SharedString::from(nsh_core::t!(name))))
                .flex_1()
                .w(ACTIVITY_ITEM)
                .gap_1()
                .indicator_style(|s: StyleRefinement| {
                    s.left(px(0.0))
                        .right(px(0.0))
                        .rounded(move || theme().radius)
                        .bg(move || theme().sidebar_accent)
                })
                .children(top.into_iter().map(place).collect::<Vec<_>>())
                .child(view().flex_1())
                .children(bottom.into_iter().map(place).collect::<Vec<_>>()),
        )
}

/// The status bar along the window's foot: `start` items at its start,
/// `end` items at its end (small buttons and menus of the `ui` layer).
pub(crate) fn status_bar(start: impl IntoElement, end: impl IntoElement) -> impl IntoElement {
    view()
        .flex_row()
        .items_center()
        .justify_between()
        .gap_2()
        .min_h(STATUS_BAR_HEIGHT)
        .px_1()
        .bg(move || theme().card)
        .border_t(HAIRLINE)
        .border_color(move || theme().border)
        .child(view().flex_row().items_center().gap_1().child(start))
        .child(view().flex_row().items_center().gap_1().child(end))
}
