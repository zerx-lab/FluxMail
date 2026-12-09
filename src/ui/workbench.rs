//! The workbench's chrome on the desktops: a borderless title bar over the
//! window's glass/sidebar surface (holding the sidebar toggle, account
//! switcher or open tabs, and pill search), and a slim activity rail down the
//! start edge (navigation places, quick account badges with unread counts,
//! light/dark toggle pill, appearance palette and settings).

use std::hash::Hash;

use nsh_base::{button, tab, tabs, theme, title_bar};
use nsh_core::{
    element::{LayoutAnimation, LayoutCurve, LayoutTransition, StyleRefinement, animate_layout},
    geometry::Axis,
    prelude::*,
};

use super::{
    appearance::sidebar_surface,
    avatar::avatar_color,
    button::{ButtonSize, sized_icon_button},
    icon::{Icon, IconSize, icon},
    motion::{BASE_MS, FAST_MS, SOFT_SETTLE, fade_in, settle},
    tokens::{
        ACTIVITY_BAR_WIDTH, ACTIVITY_ITEM, HAIRLINE, RING_WIDTH, SEARCH_MAX_WIDTH, TAB_HEIGHT,
        TAB_MAX_WIDTH, TITLE_BAR_HEIGHT, small_radius,
    },
    tooltip::tip,
};
use crate::{
    i18n::tr,
    store::{ThemeMode, use_preferences},
};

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
    view().bg(move || sidebar_surface(prefs)).child(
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

/// An account entry for the top account switcher and activity rail.
#[derive(Clone, PartialEq)]
pub(crate) struct AccountChip<T> {
    pub(crate) value: T,
    pub(crate) label: SharedString,
    pub(crate) initial: SharedString,
    pub(crate) color_key: SharedString,
    pub(crate) unread: u32,
}

/// Top-bar account switcher pill strip: "All Accounts" followed by each
/// account with a colored initial badge.
pub(crate) fn account_switcher<T: Copy + Eq + Hash + 'static>(
    all_label: &'static str,
    items: impl Fn() -> Vec<AccountChip<T>> + 'static,
    selected: impl Fn() -> Option<T> + Copy + 'static,
    on_select: impl Fn(Option<T>) + Copy + 'static,
) -> impl IntoElement {
    let reduced = reduce_motion();
    let all_active = move || selected().is_none();
    let all_btn = settle(
        button()
            .flex_row()
            .items_center()
            .gap_1p5()
            .min_h(TAB_HEIGHT)
            .px_3()
            .rounded_full()
            .selected(all_active)
            .style_when(all_active, |s| {
                s.bg(move || theme().card)
                    .border(HAIRLINE)
                    .border_color(move || theme().border)
                    .shadow_xs()
            })
            .hover(|s| s.bg(move || theme().sidebar_accent))
            .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring))
            .on_press(move || on_select(None)),
        reduced,
    )
    .child(icon(Icon::Inbox, IconSize::Sm).text_color(move || {
        if all_active() {
            theme().foreground
        } else {
            theme().muted_foreground
        }
    }))
    .child(
        text(tr(all_label))
            .text_sm()
            .font_weight(FontWeight::MEDIUM)
            .text_color(move || {
                if all_active() {
                    theme().foreground
                } else {
                    theme().muted_foreground
                }
            }),
    );
    let accounts = each(
        items,
        |item: &AccountChip<T>| item.value,
        move |item, _| {
            let value = item.with_untracked(|item| item.value);
            let active = move || selected() == Some(value);
            settle(
                button()
                    .flex_row()
                    .items_center()
                    .gap_1p5()
                    .min_h(TAB_HEIGHT)
                    .px_2p5()
                    .rounded_full()
                    .selected(active)
                    .style_when(active, |s| {
                        s.bg(move || theme().card)
                            .border(HAIRLINE)
                            .border_color(move || theme().border)
                            .shadow_xs()
                    })
                    .hover(|s| s.bg(move || theme().sidebar_accent))
                    .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring))
                    .on_press(move || on_select(Some(value))),
                reduced,
            )
            .child(
                text(move || item.with(|item| item.initial.clone()))
                    .text_xs()
                    .font_weight(FontWeight::BOLD)
                    .text_color(move || item.with(|item| avatar_color(&item.color_key))),
            )
            .child(
                text(move || item.with(|item| item.label.clone()))
                    .truncate()
                    .max_w(px(120.0))
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(move || {
                        if active() {
                            theme().foreground
                        } else {
                            theme().muted_foreground
                        }
                    }),
            )
        },
    );
    view()
        .flex_row()
        .items_center()
        .gap_1()
        .child(all_btn)
        .child(accounts)
}

/// Compact account avatar button for the activity rail, with an unread count pill.
pub(crate) fn account_rail_item<T: Copy + PartialEq + 'static>(
    chip: ReadSignal<AccountChip<T>>,
    selected: impl Fn() -> bool + Copy + 'static,
    on_press: impl Fn() + 'static,
) -> impl IntoElement {
    let reduced = reduce_motion();
    let label = move || chip.with(|c| c.label.to_string());
    let unread = move || chip.with(|c| c.unread);
    settle(
        button()
            .relative()
            .size(ACTIVITY_ITEM)
            .items_center()
            .justify_center()
            .rounded(move || theme().radius)
            .accessibility_label(move || Some(SharedString::from(label())))
            .tooltip(tip(label, Placement::Right))
            .selected(selected)
            .style_when(selected, |s| s.bg(move || theme().sidebar_accent))
            .hover(|s| s.bg(move || theme().sidebar_accent.opacity(0.6)))
            .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring))
            .on_press(on_press),
        reduced,
    )
    .child(
        view()
            .size(px(24.0))
            .rounded(px(7.0))
            .items_center()
            .justify_center()
            .bg(move || chip.with(|c| avatar_color(&c.color_key)))
            .child(
                text(move || chip.with(|c| c.initial.clone()))
                    .text_xs()
                    .font_weight(FontWeight::BOLD)
                    .text_color(move || {
                        theme()
                            .color("avatar-foreground")
                            .unwrap_or(theme().primary_foreground)
                    }),
            ),
    )
    .child(when(
        move || unread() > 0,
        move || {
            view()
                .absolute()
                .top(px(0.0))
                .right(px(0.0))
                .min_w(px(15.0))
                .h(px(15.0))
                .px_1()
                .rounded_full()
                .items_center()
                .justify_center()
                .bg(move || theme().primary)
                .child(
                    text(move || SharedString::from(unread().min(99).to_string()))
                        .text_xs()
                        .font_weight(FontWeight::BOLD)
                        .text_color(move || theme().primary_foreground)
                        .accessibility_elements_hidden(true),
                )
        },
    ))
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
                    .size(px(26.0))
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
                    .size(px(26.0))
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

/// The activity bar: `top` places from the window's top, `middle` quick
/// account badges, `tools` utility controls above `bottom` places at its foot.
pub(crate) fn activity_bar<T: Copy + PartialEq + 'static>(
    name: &'static str,
    top: Vec<Activity<T>>,
    middle: impl IntoElement,
    tools: impl IntoElement,
    bottom: Vec<Activity<T>>,
    selected: impl Fn() -> T + Copy + 'static,
    on_select: impl Fn(T) + Copy + 'static,
) -> impl IntoElement {
    let prefs = use_preferences();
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
        .pt_1()
        .pb_3()
        .gap_2()
        .bg(move || sidebar_surface(prefs))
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
                .child(middle)
                .child(view().flex_1())
                .child(tools)
                .children(bottom.into_iter().map(place).collect::<Vec<_>>()),
        )
}
