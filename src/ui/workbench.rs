//! The workbench's chrome on the desktops: a crisp borderless title bar
//! (holding the sidebar toggle, open workspace tabs, and compact command search),
//! and a slim activity rail down the start edge (Mail / Contacts navigation,
//! light/dark toggle pill, appearance palette and settings).

use std::hash::Hash;

use nsh_base::{button, tab, tabs, theme, title_bar};
use nsh_core::{
    element::{Style, StyleRefinement},
    geometry::Axis,
    prelude::*,
};

use super::{
    UiLabel,
    appearance::{content_surface, sidebar_surface},
    button::{ButtonSize, sized_icon_button},
    icon::{Icon, IconSize, icon},
    motion::{FAST_MS, INSTANT_MS, fade_in, settle},
    tokens::{
        ACTIVITY_BAR_WIDTH, ACTIVITY_ITEM, HAIRLINE, RING_WIDTH, TAB_HEIGHT, TAB_MAX_WIDTH,
        TAB_MIN_WIDTH, TITLE_BAR_HEIGHT,
    },
    tooltip::tip,
};
use crate::{
    i18n::tr,
    store::{ThemeMode, use_preferences},
};

/// How readily a tab with a fixed label gives up width beside one titled
/// by its content (which shrinks at 1): too little to move it a pixel
/// while a titled tab still can, and its whole share once none can.
const LABEL_TAB_SHRINK: f32 = 0.001;

/// The window's title bar. Reserve a slot for the mailbox sidebar toggle
/// after the system's window buttons so switching pages leaves the tabs
/// aligned. Gaps and unused space drag the window. Keep the bar in full
/// screen too: the tabs live here.
pub(crate) fn titlebar(
    leading: impl IntoElement,
    start: impl IntoElement,
    end: impl IntoElement,
) -> impl IntoElement {
    let prefs = use_preferences();
    view()
        .test_id("workbench-titlebar")
        .min_h(TITLE_BAR_HEIGHT)
        .bg(move || content_surface(prefs))
        .border_b(HAIRLINE)
        .border_color(move || theme().border)
        .child(
            title_bar()
                .flex_1()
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
                        .flex_shrink(0.0)
                        .flex_row()
                        .items_center()
                        .justify_end()
                        .gap_2()
                        .pe_3()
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
        .on_press(toggle)
}

/// A tab of the strip: its value, glyph, fallback label key, optional dynamic
/// title (e.g. a compose tab's subject), and whether the person can close it.
#[derive(Clone, PartialEq)]
pub(crate) struct StripTab<T> {
    pub(crate) value: T,
    pub(crate) glyph: Icon,
    pub(crate) label: UiLabel,
    pub(crate) title: Option<SharedString>,
    pub(crate) closable: bool,
}

/// The strip of open tabs (`items`, tracked), named by the translation of
/// `name`. One Tab stop, the arrows move between tabs and show the one they
/// reach; one selection fill slides to the tab shown. A closable tab has
/// its close button inside its end (named "Close <tab>"); `on_close` gets
/// its value. A tab that opens fades in. Cmd/Alt+1–9 select by strip position.
pub(crate) fn tab_strip<T: Copy + Eq + Hash + 'static>(
    name: &'static str,
    items: impl Fn() -> Vec<StripTab<T>> + 'static,
    selected: impl Fn() -> T + Copy + 'static,
    on_select: impl Fn(T) + Copy + 'static,
    on_close: impl Fn(T) + Copy + 'static,
) -> impl IntoElement {
    let reduced = reduce_motion();
    let items = computed(items);
    let count = computed(move || items.with(Vec::len));
    for (index, number) in (1..=9).enumerate() {
        // Bind only occupied positions. Keep a binding when its tab changes.
        let occupied = computed(move || index < count.get());
        effect(move || {
            if occupied.get() {
                let select = move || {
                    let value =
                        items.with_untracked(|items| items.get(index).map(|item| item.value));
                    if let Some(value) = value {
                        on_select(value);
                    }
                };
                // The default focus policy lets Cmd+digit switch from an input
                // but leaves Alt/Option+digit to the editor.
                on_key(&format!("cmd+{number}"), move |_| select());
                on_key(&format!("alt+{number}"), move |_| select());
            }
        });
    }
    let strip = each(
        items,
        |item: &StripTab<T>| item.value,
        move |item, _| {
            let StripTab {
                value,
                glyph,
                closable,
                ..
            } = item.get_untracked();
            let current = move || selected() == value;
            let display = move || {
                item.with(|tab| {
                    tab.title
                        .clone()
                        .filter(|text| !text.trim().is_empty())
                        .unwrap_or_else(|| tab.label.resolve())
                })
            };
            let entrance = motion().entering(fade_in(FAST_MS));
            let tab = tab()
                .selected(current)
                .on_press(move |_: &()| on_select(value))
                .flex_row()
                .items_center()
                .gap_1p5()
                .w_full()
                .min_w(px(0.0))
                .min_h(TAB_HEIGHT)
                .max_w(TAB_MAX_WIDTH)
                .overflow_hidden()
                .ps_2p5()
                .rounded(px(7.0))
                .hover(|s| s.bg(move || theme().secondary.opacity(0.7)))
                .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring))
                .transition_colors()
                .duration(INSTANT_MS)
                .child(
                    icon(glyph, IconSize::Sm)
                        .flex_shrink(0.0)
                        .text_color(move || {
                            if current() {
                                theme().primary
                            } else {
                                theme().muted_foreground
                            }
                        }),
                )
                .child(
                    text(display)
                        .flex_1()
                        .min_w(px(0.0))
                        .truncate()
                        .text_xs()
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
            // Whether the tab is titled by what it holds (a draft's
            // subject) rather than by its fixed label.
            let titled = move || {
                item.with(|tab| {
                    tab.title
                        .as_ref()
                        .is_some_and(|text| !text.trim().is_empty())
                })
            };
            // Where the strip runs out of room, the titled tabs give way
            // first; a fixed label is short, and any cut costs it most of
            // its word. Those follow only once the titled ones are at
            // their least.
            let shrink = move || {
                if !closable {
                    0.0
                } else if titled() {
                    1.0
                } else {
                    LABEL_TAB_SHRINK
                }
            };
            view()
                .relative()
                .min_w(if closable { TAB_MIN_WIDTH } else { px(0.0) })
                .max_w(TAB_MAX_WIDTH)
                .flex_shrink(shrink)
                .overflow_hidden()
                .rounded(px(7.0))
                // A title can be cut, and its tooltip reads it out whole;
                // a fixed label always shows whole, so it has none.
                .tooltip(
                    tip(move || display().to_string(), Placement::Bottom)
                        .disabled(move || !titled()),
                )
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
                                nsh_core::t!("tabs.close", name = display())
                            })
                            .hover(|s| s.bg(move || theme().foreground.opacity(0.08)))
                            .active(|s| s.bg(move || theme().foreground.opacity(0.14)))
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
        .min_w(px(0.0))
        // Views do not shrink unless told to: without this the strip keeps
        // its tabs' full widths and its end is cut instead.
        .flex_shrink(1.0)
        .overflow_hidden()
        .gap_1()
        .indicator_style(|s: StyleRefinement| {
            s.top(px(0.0))
                .bottom(px(0.0))
                .rounded(px(7.0))
                .bg(move || theme().secondary)
                .border(HAIRLINE)
                .border_color(move || theme().border)
        })
        .child(strip)
}

/// Title-bar bell trigger that opens the background task / outbox queue
/// popover. Its tooltip stays away while `popup_open` (tracked): the
/// popover opens where the tooltip shows.
pub(crate) fn notification_bell_trigger(
    active_count: impl Fn() -> usize + Copy + 'static,
    has_failed: impl Fn() -> bool + Copy + 'static,
    label: impl Fn() -> String + Copy + 'static,
    popup_open: impl Fn() -> bool + 'static,
) -> View {
    view()
        .role(AccessibilityRole::Button)
        .label(move || SharedString::from(label()))
        .focusable(true)
        .flex_row()
        .items_center()
        .justify_center()
        .gap_1()
        .min_w(ButtonSize::Sm.height())
        .min_h(ButtonSize::Sm.height())
        .flex_shrink(0.0)
        .px_1p5()
        .rounded(px(7.0))
        .hover(|s| s.bg(move || theme().secondary))
        .active(|s| s.bg(move || theme().secondary.opacity(0.75)))
        .expanded_style(Style::from(
            StyleRefinement::default().bg(move || theme().secondary),
        ))
        .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring))
        .transition_colors()
        .duration(INSTANT_MS)
        .tooltip(tip(label, Placement::Bottom).disabled(popup_open))
        .child(icon(Icon::Bell, IconSize::Sm).text_color(move || {
            if has_failed() {
                theme().destructive
            } else if active_count() > 0 {
                theme().primary
            } else {
                theme().foreground.opacity(0.75)
            }
        }))
        .child(when(
            move || active_count() > 0 || has_failed(),
            move || {
                view()
                    .min_w(px(16.0))
                    .h(px(16.0))
                    .px_1()
                    .rounded_full()
                    .items_center()
                    .justify_center()
                    .bg(move || {
                        if has_failed() {
                            theme().destructive
                        } else {
                            theme().primary
                        }
                    })
                    .child(
                        text(move || {
                            let count = active_count();
                            if count > 99 {
                                SharedString::from("99+")
                            } else {
                                SharedString::from(count.to_string())
                            }
                        })
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(move || theme().primary_foreground),
                    )
            },
        ))
}

/// A place of the activity bar: its value, glyph and localized/dynamic label.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Activity<T> {
    value: T,
    glyph: Icon,
    label: UiLabel,
}

pub(crate) fn activity<T>(value: T, glyph: Icon, label: impl Into<UiLabel>) -> Activity<T> {
    Activity {
        value,
        glyph,
        label: label.into(),
    }
}

/// Vertical light/dark theme toggle pill for the bottom of the activity rail.
pub(crate) fn theme_toggle_pill(
    mode: impl Fn() -> ThemeMode + Copy + 'static,
    on_change: impl Fn(ThemeMode) + Copy + 'static,
) -> impl IntoElement {
    let reduced = reduce_motion();
    let is_light = move || mode() == ThemeMode::Light;
    let is_dark = move || mode() == ThemeMode::Dark;
    view()
        .p(px(2.0))
        .gap_0p5()
        .rounded_full()
        .bg(move || theme().sidebar_accent.opacity(0.7))
        .border(HAIRLINE)
        .border_color(move || theme().border)
        .child(
            settle(
                button()
                    .size(px(22.0))
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .accessibility_label(move || {
                        Some(SharedString::from(nsh_core::t!(
                            "appearance.mode.toggle_light"
                        )))
                    })
                    .tooltip(tip(tr("appearance.mode.light"), Placement::Right))
                    .style_when(is_light, |s| s.bg(move || theme().card).shadow_xs())
                    .hover(|s| s.bg(move || theme().card.opacity(0.6)))
                    .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring))
                    .on_press(move || on_change(ThemeMode::Light)),
                reduced,
            )
            .child(icon(Icon::Sun, IconSize::Sm).text_color(move || {
                if is_light() {
                    theme().foreground
                } else {
                    theme().muted_foreground
                }
            })),
        )
        .child(
            settle(
                button()
                    .size(px(22.0))
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .accessibility_label(move || {
                        Some(SharedString::from(nsh_core::t!(
                            "appearance.mode.toggle_dark"
                        )))
                    })
                    .tooltip(tip(tr("appearance.mode.dark"), Placement::Right))
                    .style_when(is_dark, |s| s.bg(move || theme().card).shadow_xs())
                    .hover(|s| s.bg(move || theme().card.opacity(0.6)))
                    .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring))
                    .on_press(move || on_change(ThemeMode::Dark)),
                reduced,
            )
            .child(icon(Icon::Moon, IconSize::Sm).text_color(move || {
                if is_dark() {
                    theme().foreground
                } else {
                    theme().muted_foreground
                }
            })),
        )
}

/// The activity bar: `top` places from the window's top, `tools` utility
/// controls above `bottom` places at its foot.
pub(crate) fn activity_bar<T: Copy + Eq + Hash + 'static>(
    name: &'static str,
    top: impl IntoReactive<Vec<Activity<T>>>,
    tools: impl IntoElement,
    bottom: impl IntoReactive<Vec<Activity<T>>>,
    selected: impl Fn() -> T + Copy + 'static,
    on_select: impl Fn(T) + Copy + 'static,
) -> impl IntoElement {
    let prefs = use_preferences();
    let reduced = reduce_motion();
    let make_row = move |entry: ReadSignal<Activity<T>>| {
        let Activity { value, glyph, .. } = entry.get_untracked();
        let current = move || selected() == value;
        let label_for_a11y = move || Some(entry.with(|a| a.label.resolve()));
        let label_for_tip = move || entry.with(|a| a.label.resolve().to_string());
        settle(
            tab()
                .selected(current)
                .on_press(move |_: &()| on_select(value))
                .accessibility_label(label_for_a11y)
                .tooltip(tip(label_for_tip, Placement::Right))
                .size(ACTIVITY_ITEM)
                .items_center()
                .justify_center()
                .rounded(move || theme().radius)
                .hover(|s| s.bg(move || theme().sidebar_accent.opacity(0.6)))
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
        .pt_1p5()
        .pb_2p5()
        .gap_1p5()
        .bg(move || sidebar_surface(prefs))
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
                .child(each(
                    top,
                    |item: &Activity<T>| item.value,
                    move |entry, _| make_row(entry),
                ))
                .child(view().flex_1())
                .child(tools)
                .child(each(
                    bottom,
                    |item: &Activity<T>| item.value,
                    move |entry, _| make_row(entry),
                )),
        )
}
