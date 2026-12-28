//! The workbench's chrome on the desktops: a compact title bar
//! (holding the sidebar toggle, open workspace tabs, and compact command search),
//! and a slim activity rail down the start edge (Mail / Contacts navigation,
//! the accounts whose mail shows, light/dark toggle pill, appearance palette
//! and settings).

use std::{hash::Hash, sync::Arc};

use nsh_base::{ButtonElement, button, tab, tabs, theme, title_bar};
use nsh_core::platform::Os;
use nsh_core::{
    AccessibilityValue, RevealOptions,
    element::{Style, StyleRefinement},
    geometry::Axis,
    prelude::*,
};

use super::{
    UiLabel,
    button::{ButtonSize, sized_icon_button},
    glass,
    icon::{Icon, IconSize, icon},
    motion::{FAST_MS, INSTANT_MS, fade_in, settle},
    pane::unread_value,
    provider::provider_badge,
    theme::{primary_hover, primary_pressed},
    tokens::{
        ACTIVITY_BAR_WIDTH, ACTIVITY_ITEM, DISABLED_OPACITY, GROUP_BUTTON, GROUP_INSET, HAIRLINE,
        RING_WIDTH, TAB_BLEED, TAB_HEIGHT, TAB_MAX_WIDTH, TAB_MIN_WIDTH, TITLE_BAR_HEIGHT,
        small_radius,
    },
    tooltip::tip,
    window_controls::caption_controls,
};
use crate::{i18n::tr, store::ThemeMode};

/// How readily a tab with a fixed label gives up width beside one titled
/// by its content (which shrinks at 1): too little to move it a pixel
/// while a titled tab still can, and its whole share once none can.
const LABEL_TAB_SHRINK: f32 = 0.001;

/// The window's title bar. `leading` (the sidebar toggle) keeps its room
/// after the system's window buttons also while it holds nothing, so
/// switching pages leaves the tabs where they are. Gaps and unused space
/// drag the window. Keep the bar in full screen too: the tabs live here.
/// The shell under it is its surface.
pub(crate) fn titlebar(
    leading: impl IntoElement,
    start: impl IntoElement,
    end: impl IntoElement,
) -> impl IntoElement {
    view()
        .test_id("workbench-titlebar")
        .min_h(TITLE_BAR_HEIGHT)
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
                                .flex_shrink(0.0)
                                .min_w(ButtonSize::Sm.height())
                                .flex_row()
                                .items_center()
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
                        .when(os() != Os::Windows, |row| row.pe_2())
                        .child(end)
                        .child(caption_controls()),
                ),
        )
}

/// The sidebar's disclosure stays mounted while the sidebar opens and
/// closes. Its label and tooltip name the next action.
pub(crate) fn sidebar_toggle(
    open: impl Fn() -> bool + Copy + 'static,
    toggle: impl Fn() + 'static,
) -> impl IntoElement {
    let label = move || {
        tr(if open() {
            "workbench.hide_sidebar"
        } else {
            "workbench.show_sidebar"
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
    pub(crate) busy: bool,
    pub(crate) closable: bool,
}

/// The strip of open tabs (`items`, tracked), named by the translation of
/// `name`. One Tab stop, the arrows move between tabs and show the one they
/// reach; one selection fill slides to the tab shown. A closable tab has
/// its close button inside its end (named "Close <tab>"); `on_close` gets
/// its value. A tab that opens fades in. Cmd/Alt+1–9 select by strip position.
pub(crate) fn tab_strip<T: Copy + Eq + Hash + 'static>(
    name: &'static str,
    body: ElementRef,
    items: impl Fn() -> Vec<StripTab<T>> + 'static,
    selected: impl Fn() -> T + Copy + 'static,
    on_select: impl Fn(T) + Copy + 'static,
    on_close: impl Fn(T) + Copy + 'static,
) -> impl IntoElement {
    let reduced = reduce_motion();
    let selection = glass::selection();
    let items = computed(items);
    let count = computed(move || items.with(Vec::len));
    // Track keyboard ownership, not selection: a pointer can close a
    // background tab while focus stays in the visible editor or on the rail.
    let focused_tab = stored(None::<T>);
    let body_focused = stored(false);
    let previous = stored(untracked(selected));
    body.on_focus_in(move || {
        body_focused.replace(true);
    });
    body.on_focus_out(move || {
        body_focused.replace(false);
    });
    let viewport = signal(Points::ZERO);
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
            let busy = move || item.with(|tab| tab.busy);
            let row = element_ref();
            let target = element_ref();
            // The tab with the room its edge and shadow take.
            let room = element_ref();
            let reveal = move || room.reveal(RevealOptions::default().animated(false));
            row.on_focus_in(move || {
                focused_tab.replace(Some(value));
                reveal();
            });
            row.on_focus_out(move || {
                focused_tab.replace(None);
            });
            effect(move || {
                if !current() {
                    return;
                }
                // A removal can move this tab even when it stays selected.
                let _ = (count.get(), viewport.get());
                let old = previous.replace(value);
                let owner = if body_focused.get() {
                    Some(old)
                } else {
                    focused_tab.get()
                };
                if let Some(owner) = owner
                    && owner != value
                    && !items.with_untracked(|tabs| tabs.iter().any(|tab| tab.value == owner))
                {
                    focused_tab.replace(None);
                    target.focus();
                }
                reveal();
            });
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
                .element_ref(&target)
                .selected(current)
                .on_press(move |_: &()| on_select(value))
                .flex_row()
                .items_center()
                .gap_2()
                .w_full()
                .min_w(px(0.0))
                .min_h(TAB_HEIGHT)
                .max_w(TAB_MAX_WIDTH)
                .overflow_hidden()
                .ps_2p5()
                .rounded(move || theme().radius)
                .hover(|s| s.bg(move || theme().foreground.opacity(0.045)))
                .active(|s| s.bg(move || theme().foreground.opacity(0.085)))
                .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring))
                .child(
                    when(busy, move || {
                        icon(Icon::Loader, IconSize::Md)
                            .text_color(move || theme().primary)
                            .when(!reduced, |icon| icon.animate_spin())
                    })
                    .otherwise(move || {
                        icon(glyph, IconSize::Md).text_color(move || {
                            if current() {
                                theme().foreground
                            } else {
                                theme().muted_foreground
                            }
                        })
                    }),
                )
                .child(
                    text(display)
                        .flex_1()
                        .min_w(px(0.0))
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
                .element_ref(&row)
                .on_layout(move |_: &Bounds<Points>| {
                    if current() {
                        reveal();
                    }
                })
                .relative()
                .min_w(if closable { TAB_MIN_WIDTH } else { px(0.0) })
                .max_w(TAB_MAX_WIDTH)
                .flex_shrink(shrink)
                .rounded(move || theme().radius)
                // A title can be cut, and its tooltip reads it out whole;
                // a fixed label always shows whole, so it has none.
                .tooltip(
                    tip(move || display().to_string(), Placement::Bottom)
                        .disabled(move || !titled()),
                )
                .bind_motion(&entrance)
                .child(
                    view()
                        .element_ref(&room)
                        .absolute()
                        .top(px(-TAB_BLEED.0))
                        .bottom(px(-TAB_BLEED.0))
                        .left(px(-TAB_BLEED.0))
                        .right(px(-TAB_BLEED.0))
                        .pointer_events(PointerEvents::None),
                )
                .child(settle(tab, reduced))
                .child(closable.then(|| {
                    view()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .right_1()
                        .justify_center()
                        .tooltip(
                            tip(tr("tabs.compose_busy"), Placement::Bottom)
                                .disabled(move || !busy()),
                        )
                        .child(
                            sized_icon_button(ButtonSize::Xs, Icon::Close, move || {
                                nsh_core::t!("tabs.close", name = display())
                            })
                            .busy(busy)
                            .disabled(busy)
                            .hover(|s| s.bg(move || theme().foreground.opacity(0.08)))
                            .active(|s| s.bg(move || theme().foreground.opacity(0.14)))
                            .on_press(move || on_close(value)),
                        )
                }))
        },
    );
    // The strip still gives up width in the original order. Only the
    // overflow beyond its tabs' minimum widths belongs to the scroll view.
    scroll()
        .horizontal()
        .scrollbar(false)
        .test_id("workbench-tabs")
        .h(px(TAB_HEIGHT.0 + 2.0 * TAB_BLEED.0))
        // The tabs stay where they were without the room around them.
        .mx(px(-TAB_BLEED.0))
        .min_w(px(0.0))
        .flex_shrink(1.0)
        .on_layout(move |bounds: &Bounds<Points>| viewport.set(bounds.size.width))
        .child(
            tabs()
                .orientation(Axis::Horizontal)
                .accessibility_label(move || Some(SharedString::from(nsh_core::t!(name))))
                .flex_row()
                .items_center()
                .min_w(px(0.0))
                .flex_shrink(1.0)
                .gap_1()
                .p(TAB_BLEED)
                .indicator_style(move |s: StyleRefinement| {
                    selection(
                        s.top(TAB_BLEED)
                            .bottom(TAB_BLEED)
                            .rounded(move || theme().radius),
                    )
                })
                .child(strip),
        )
}

/// The bell's counts as screen readers hear them: none without a task.
fn bell_value(active: usize, failed: usize) -> Option<AccessibilityValue> {
    let text = match (active, failed) {
        (0, 0) => return None,
        (_, 0) => nsh_core::t!("tasks.bell_count", count = active),
        _ => nsh_core::t!("tasks.bell_failed", count = active, failed = failed),
    };
    Some(AccessibilityValue {
        text: Some(Arc::from(text)),
        ..AccessibilityValue::default()
    })
}

/// Title-bar bell trigger that opens the background task / outbox queue
/// popover, showing how many tasks are active and whether any of them
/// failed. Its tooltip stays away while `popup_open` (tracked): the
/// popover opens where the tooltip shows.
pub(crate) fn notification_bell_trigger(
    active_count: impl Fn() -> usize + Copy + 'static,
    failed_count: impl Fn() -> usize + Copy + 'static,
    label: impl Fn() -> String + Copy + 'static,
    popup_open: impl Fn() -> bool + 'static,
) -> View {
    let has_failed = move || failed_count() > 0;
    view()
        .role(AccessibilityRole::Button)
        .label(move || SharedString::from(label()))
        .accessibility_value(move || bell_value(active_count(), failed_count()))
        .focusable(true)
        .flex_row()
        .items_center()
        .justify_center()
        .gap_1()
        .min_w(ButtonSize::Sm.height())
        .min_h(ButtonSize::Sm.height())
        .flex_shrink(0.0)
        .px_1p5()
        .rounded(move || theme().radius)
        .hover(|s| s.bg(move || theme().accent))
        .active(|s| s.bg(move || theme().secondary))
        .expanded_style(Style::from(
            StyleRefinement::default().bg(move || theme().secondary),
        ))
        .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring))
        .transition_colors()
        .duration(INSTANT_MS)
        .tooltip(tip(label, Placement::Bottom).disabled(popup_open))
        .child(icon(Icon::Bell, IconSize::Md).text_color(move || {
            if has_failed() {
                theme().destructive
            } else if active_count() > 0 {
                theme().primary
            } else {
                theme().secondary_foreground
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
                        .tabular_nums()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(move || {
                            if has_failed() {
                                theme().background
                            } else {
                                theme().primary_foreground
                            }
                        }),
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
    let option = move |value, glyph, label, hint| {
        let selected = move || mode() == value;
        let label = tr(label);
        settle(
            button()
                .size(GROUP_BUTTON)
                .items_center()
                .justify_center()
                .rounded_full()
                .selected(selected)
                .accessibility_label(move || Some(SharedString::from(label())))
                .tooltip(tip(tr(hint), Placement::Right))
                .style_when(selected, |s| s.bg(move || theme().card).shadow_xs())
                .hover(|s| s.bg(move || theme().card.opacity(0.7)))
                .active(|s| s.bg(move || theme().card))
                .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring))
                .on_press(move || on_change(value)),
            reduced,
        )
        .child(icon(glyph, IconSize::Sm).text_color(move || {
            if selected() {
                theme().foreground
            } else {
                theme().muted_foreground
            }
        }))
    };
    view()
        .p(GROUP_INSET)
        .gap_0p5()
        .rounded_full()
        .bg(move || theme().sidebar_accent)
        .child(option(
            ThemeMode::Light,
            Icon::Sun,
            "appearance.mode.toggle_light",
            "appearance.mode.light",
        ))
        .child(option(
            ThemeMode::Dark,
            Icon::Moon,
            "appearance.mode.toggle_dark",
            "appearance.mode.dark",
        ))
}

/// Utility buttons line up with the places but don't participate in tab selection.
pub(crate) fn rail_tool(glyph: Icon, label: &'static str) -> nsh_base::ButtonElement {
    sized_icon_button(ButtonSize::Md, glyph, tr(label))
        .size(ACTIVITY_ITEM)
        .tooltip(tip(tr(label), Placement::Right))
}

/// A hairline between the rail's groups.
pub(crate) fn rail_divider() -> impl IntoElement {
    view()
        .self_center()
        .my_1()
        .w(GROUP_BUTTON)
        .h(HAIRLINE)
        .bg(move || theme().sidebar_border)
}

/// Every account's mail at once, at the head of the rail's accounts:
/// named by `name`, selected while the unified mailboxes show, with the
/// unread count of every inbox on its corner.
pub(crate) fn rail_all_accounts(
    name: impl Fn() -> String + Copy + 'static,
    selected: impl Fn() -> bool + Copy + 'static,
    unread: impl Fn() -> u32 + Copy + 'static,
) -> ButtonElement {
    let mark = icon(Icon::Inbox, IconSize::Sm).text_color(move || {
        if selected() {
            theme().primary
        } else {
            theme().muted_foreground
        }
    });
    rail_scope(name, selected, unread, mark)
}

/// One account of the rail: its provider's mark, named by its `address`,
/// selected while its mail shows, with its inbox's unread count on the
/// corner and the `color` the person marked it with on the one across.
pub(crate) fn rail_account(
    address: impl Fn() -> String + Copy + 'static,
    selected: impl Fn() -> bool + Copy + 'static,
    unread: impl Fn() -> u32 + Copy + 'static,
    color: impl Fn() -> Option<AdaptiveColor> + 'static,
) -> ButtonElement {
    rail_scope(
        address,
        selected,
        unread,
        provider_badge(address, RAIL_MARK),
    )
    .child(dynamic(move || {
        color().map(|color| {
            view()
                .absolute()
                .bottom(px(1.0))
                .left(px(1.0))
                .child(super::color_dot(color))
        })
    }))
}

/// The tile an account's mark sits on in the rail.
const RAIL_TILE: Points = px(26.0);
/// An account's mark inside its tile.
const RAIL_MARK: Points = px(16.0);
/// The unread count's pill: its height and least width.
const RAIL_COUNT: Points = px(14.0);
/// The write command's filled square: a step inside the places, so the
/// rail's one solid fill does not outweigh them.
const RAIL_PRIMARY: Points = px(32.0);

/// The frame of the rail's account buttons: the places' size, `mark` on a
/// card tile ringed in the accent while its mail shows (the places keep the
/// rail's one selection fill), the name in a tooltip to the side, and the
/// unread count on the corner, ringed in the rail's color so it reads
/// above the tile.
fn rail_scope(
    name: impl Fn() -> String + Copy + 'static,
    selected: impl Fn() -> bool + Copy + 'static,
    unread: impl Fn() -> u32 + Copy + 'static,
    mark: impl IntoElement,
) -> ButtonElement {
    settle(
        button()
            .accessibility_label(move || Some(SharedString::from(name())))
            .accessibility_value(move || unread_value(unread()))
            .selected(selected)
            .size(ACTIVITY_ITEM)
            .flex_shrink(0.0)
            .items_center()
            .justify_center()
            .rounded(move || theme().radius)
            .hover(|s| s.bg(move || theme().sidebar_accent.opacity(0.6)))
            .active(|s| s.bg(move || theme().sidebar_accent))
            .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring)),
        reduce_motion(),
    )
    .tooltip(tip(name, Placement::Right))
    .child(
        view()
            .size(RAIL_TILE)
            .flex_shrink(0.0)
            .items_center()
            .justify_center()
            .rounded(small_radius)
            .bg(move || theme().card)
            .border(HAIRLINE)
            .border_color(move || {
                if selected() {
                    theme().primary
                } else {
                    theme().border
                }
            })
            .style_when(selected, |s| {
                s.ring(HAIRLINE).ring_color(move || theme().primary)
            })
            .shadow_xs()
            .accessibility_elements_hidden(true)
            .child(mark),
    )
    // After the tile, so it paints above it.
    .child(when(
        move || unread() > 0,
        move || {
            view()
                .absolute()
                .top(px(1.0))
                .right(px(0.0))
                .min_w(RAIL_COUNT)
                .h(RAIL_COUNT)
                .px(px(3.0))
                .rounded_full()
                .items_center()
                .justify_center()
                .bg(move || theme().primary)
                .border(px(1.5))
                .border_color(move || theme().sidebar)
                .accessibility_elements_hidden(true)
                .child(
                    text(move || {
                        let count = unread();
                        SharedString::from(if count > 99 {
                            "99+".to_owned()
                        } else {
                            count.to_string()
                        })
                    })
                    .text_size(px(9.0))
                    .line_height(px(11.0))
                    .tabular_nums()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(move || theme().primary_foreground),
                )
        },
    ))
}

/// Folds the rail's accounts past the first few: `+N` (the accounts
/// folded away) while folded, a chevron up while unfolded. Named by
/// `label`; it reports `open` as its expanded state.
pub(crate) fn rail_fold(
    label: impl Fn() -> String + Copy + 'static,
    open: impl Fn() -> bool + Copy + 'static,
    folded: impl Fn() -> usize + Copy + 'static,
) -> ButtonElement {
    settle(
        button()
            .accessibility_label(move || Some(SharedString::from(label())))
            .expanded(move || Some(open()))
            .w(ACTIVITY_ITEM)
            .h(px(24.0))
            .flex_shrink(0.0)
            .items_center()
            .justify_center()
            .rounded(move || theme().radius)
            .hover(|s| s.bg(move || theme().sidebar_accent.opacity(0.6)))
            .active(|s| s.bg(move || theme().sidebar_accent))
            .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring)),
        reduce_motion(),
    )
    .tooltip(tip(label, Placement::Right))
    .child(dynamic(move || {
        if open() {
            icon(Icon::ChevronUp, IconSize::Sm)
                .text_color(move || theme().muted_foreground)
                .into_element()
        } else {
            text(move || SharedString::from(format!("+{}", folded())))
                .text_xs()
                .tabular_nums()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(move || theme().muted_foreground)
                .into_element()
        }
    }))
}

/// The write command at the head of the rail: a filled square, its
/// tooltip naming it and its shortcut `keys` (`keymap` notation).
pub(crate) fn rail_primary(
    glyph_icon: Icon,
    label: &'static str,
    keys: &'static str,
) -> ButtonElement {
    settle(
        button()
            .accessibility_label(move || Some(SharedString::from(nsh_core::t!(label))))
            .size(RAIL_PRIMARY)
            .self_center()
            .items_center()
            .justify_center()
            .rounded(move || theme().radius)
            .bg(move || theme().primary)
            .hover(|s| s.bg(primary_hover))
            .active(|s| s.bg(primary_pressed))
            .disabled_style(|s| s.opacity(DISABLED_OPACITY))
            .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring)),
        reduce_motion(),
    )
    .tooltip(tip(
        move || format!("{}  {}", tr(label)(), key_label(keys)),
        Placement::Right,
    ))
    .child(icon(glyph_icon, IconSize::Md).text_color(move || theme().primary_foreground))
}

fn rail_tabs(name: &'static str) -> nsh_base::TabsElement {
    let selection = glass::selection();
    tabs()
        .orientation(Axis::Vertical)
        .accessibility_label(move || Some(SharedString::from(nsh_core::t!(name))))
        .w(ACTIVITY_ITEM)
        .gap_1()
        .indicator_style(move |s: StyleRefinement| {
            selection(
                s.left(px(0.0))
                    .right(px(0.0))
                    .rounded(move || theme().radius),
            )
        })
}

fn rail_tab(
    label: impl Fn() -> String + Copy + 'static,
    selected: impl Fn() -> bool + Copy + 'static,
    on_select: impl Fn() + 'static,
) -> nsh_base::TabElement {
    settle(
        tab()
            .selected(selected)
            .on_press(on_select)
            .accessibility_label(move || Some(SharedString::from(label())))
            .size(ACTIVITY_ITEM)
            .items_center()
            .justify_center()
            .rounded(move || theme().radius)
            .hover(|s| s.bg(move || theme().sidebar_accent.opacity(0.6)))
            .active(|s| s.bg(move || theme().sidebar_accent))
            .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring)),
        reduce_motion(),
    )
}

/// Keep one vertical tab list so arrow keys cross the gap. Only the gap
/// grows; if extensions fill it, the whole rail can scroll.
#[expect(
    clippy::too_many_arguments,
    reason = "the rail's regions: primary, places, accounts, tools, bottom, and its selection"
)]
pub(crate) fn activity_bar<T: Copy + Eq + Hash + 'static>(
    name: &'static str,
    primary: impl IntoElement,
    top: impl IntoReactive<Vec<Activity<T>>>,
    accounts: impl IntoElement,
    tools: impl IntoElement,
    bottom: impl IntoReactive<Vec<Activity<T>>>,
    selected: impl Fn() -> T + Copy + 'static,
    on_select: impl Fn(T) + Copy + 'static,
) -> impl IntoElement {
    let make_row = move |entry: ReadSignal<Activity<T>>| {
        let Activity { value, glyph, .. } = entry.get_untracked();
        let current = move || selected() == value;
        let label = move || entry.with(|a| a.label.resolve().to_string());
        rail_tab(label, current, move || on_select(value))
            .tooltip(tip(label, Placement::Right))
            .child(icon(glyph, IconSize::Nav).text_color(move || {
                if current() {
                    theme().primary
                } else {
                    theme().muted_foreground
                }
            }))
            .into_element()
    };
    scroll().w(ACTIVITY_BAR_WIDTH).child(
        rail_tabs(name)
            .self_center()
            .flex_grow(1.0)
            .py_3()
            .child(primary)
            .child(rail_divider())
            .child(each(
                top,
                |item: &Activity<T>| item.value,
                move |entry, _| make_row(entry),
            ))
            .child(accounts)
            .child(view().flex_1())
            .child(tools)
            .child(each(
                bottom,
                |item: &Activity<T>| item.value,
                move |entry, _| make_row(entry),
            )),
    )
}
