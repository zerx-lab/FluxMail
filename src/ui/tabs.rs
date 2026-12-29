//! A list of places, exactly one current: a sidebar's mailboxes, the
//! settings' tabs. `nsh_base`'s tab list: one Tab stop, the arrows move
//! between the items and select the one they reach, Space and Return press;
//! each item is a tab named by its label. One selection indicator slides
//! to the current item natively (a spring; at once with reduced motion).

use std::{hash::Hash, rc::Rc};

use nsh_base::{button, tab, tabs, theme};
use nsh_core::{geometry::Axis, prelude::*};

use super::{
    UiLabel,
    button::ButtonSize,
    glass::{self, control},
    icon::{Icon, IconSize, icon},
    menu::context_menu,
    motion::settle,
    pane::{count_badge, selection_stop, shares_selection, sidebar_layout, unread_value},
    theme::primary_hover,
    tokens::{
        GROUP_INSET, HAIRLINE, RING_WIDTH, TAB_BAND_HEIGHT, control_height, small_radius,
        touch_slop, touch_slop_across,
    },
};
use crate::i18n::tr;

/// The room between two groups of a sidebar's places.
const GROUP_GAP: Points = px(14.0);

/// How a list looks, which follows where it sits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TabsVariant {
    /// A sidebar's column of places: full-width rows, the current one on
    /// the sidebar's selection.
    Sidebar,
    /// A segmented row above the content it switches, centered.
    Segmented,
    /// An inspector's sections, with a moving rule under the active section.
    Underline,
}

/// Reactive unread count callback with pointer equality so `TabItem` works in `each`.
#[derive(Clone)]
pub(crate) struct BadgeFn(Rc<dyn Fn() -> u32>);

impl PartialEq for BadgeFn {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for BadgeFn {}

/// The items of an item's context menu, made with its row, with pointer
/// equality so `TabItem` works in `each`.
#[derive(Clone)]
pub(crate) struct MenuFn(Rc<dyn Fn() -> Vec<AnyElement>>);

impl PartialEq for MenuFn {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for MenuFn {}

/// One item: its value, its glyph, its label, the optional count at its end
/// and the optional context menu it opens.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct TabItem<T> {
    value: T,
    glyph: Icon,
    label: UiLabel,
    badge: Option<BadgeFn>,
    menu: Option<MenuFn>,
    apart: bool,
}

pub(crate) fn tab_item<T>(value: T, glyph: Icon, label: impl Into<UiLabel>) -> TabItem<T> {
    TabItem {
        value,
        glyph,
        label: label.into(),
        badge: None,
        menu: None,
        apart: false,
    }
}

impl<T> TabItem<T> {
    /// The unread messages of a sidebar's place (tracked), at the row's
    /// end while there are any; screen readers hear it as the tab's value.
    pub(crate) fn badge(mut self, count: impl Fn() -> u32 + 'static) -> Self {
        self.badge = Some(BadgeFn(Rc::new(count)));
        self
    }

    /// Starts another group of a sidebar's places: room above the item.
    pub(crate) fn apart(mut self, apart: bool) -> Self {
        self.apart = apart;
        self
    }

    /// The commands of the item's context menu (a right click, a long
    /// press, the keyboard's menu key), made once with its row.
    pub(crate) fn menu(mut self, items: impl Fn() -> Vec<AnyElement> + 'static) -> Self {
        self.menu = Some(MenuFn(Rc::new(items)));
        self
    }
}

/// A list of `items` named by the translation of `label` for screen
/// readers. The caller owns the value: `selected` reads it, `on_select` sets
/// the one the person moved to.
pub(crate) fn tab_list<T: Copy + Eq + Hash + 'static>(
    variant: TabsVariant,
    label: &'static str,
    items: impl IntoReactive<Vec<TabItem<T>>>,
    selected: impl Fn() -> T + 'static,
    on_select: impl Fn(T) + 'static,
) -> impl IntoElement {
    let selected: Rc<dyn Fn() -> T> = Rc::new(selected);
    let on_select: Rc<dyn Fn(T)> = Rc::new(on_select);
    let reduced = reduce_motion();
    let rows = each(
        items,
        |item: &TabItem<T>| item.value,
        move |entry, _| {
            let TabItem {
                value,
                glyph,
                badge,
                menu,
                apart,
                ..
            } = entry.get_untracked();
            let current = {
                let selected = Rc::clone(&selected);
                move || selected() == value
            };
            let on_select = Rc::clone(&on_select);
            let item = tab()
                .selected(current.clone())
                .on_press(move |_: &()| on_select(value))
                .when(apart, |item| item.mt(GROUP_GAP))
                .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring));
            let item = match variant {
                TabsVariant::Sidebar => {
                    let item = match selection_stop(current.clone()) {
                        Some(element) => item.element_ref(&element),
                        None => item,
                    };
                    let shown = current.clone();
                    sidebar_layout(item)
                        .hover(move |s| {
                            let shown = shown.clone();
                            s.bg(move || {
                                // The selection is behind the tab: a wash dims it.
                                if shown() {
                                    AdaptiveColor::TRANSPARENT
                                } else {
                                    theme().sidebar_accent.opacity(0.6)
                                }
                            })
                        })
                        .active(|s| s.bg(move || theme().sidebar_accent))
                }
                TabsVariant::Segmented => {
                    let height = px(control_height().0 - 2.0 * GROUP_INSET.0);
                    item.flex_row()
                        .items_center()
                        .gap_2()
                        .min_h(height)
                        .hit_slop(touch_slop(height))
                        .px_2p5()
                        .rounded(small_radius)
                        .hover(|s| s.bg(move || theme().card.opacity(0.5)))
                }
                TabsVariant::Underline => item
                    .flex_row()
                    .items_center()
                    .flex_shrink(1.0)
                    .gap_2()
                    .px_1()
                    .min_h(TAB_BAND_HEIGHT)
                    .hover(|s| s.bg(move || theme().foreground.opacity(0.035)))
                    .active(|s| s.bg(move || theme().foreground.opacity(0.07))),
            };
            let item = match &badge {
                Some(BadgeFn(count)) => {
                    let count = Rc::clone(count);
                    item.accessibility_value(move || unread_value(count()))
                }
                None => item,
            };
            let glyph_color = {
                let current = current.clone();
                move || match variant {
                    TabsVariant::Sidebar if current() => theme().sidebar_primary,
                    TabsVariant::Segmented | TabsVariant::Underline if current() => {
                        theme().foreground
                    }
                    _ => theme().muted_foreground,
                }
            };
            let label_color = move || match variant {
                TabsVariant::Sidebar if current() => theme().sidebar_accent_foreground,
                TabsVariant::Sidebar => theme().sidebar_foreground,
                _ if current() => theme().foreground,
                _ => theme().muted_foreground,
            };
            let label_text = text(move || entry.with(|tab| tab.label.resolve()))
                .truncate()
                .text_color(label_color);
            let (label_text, size) = match variant {
                TabsVariant::Sidebar => (label_text.flex_1().text_sm(), IconSize::Md),
                TabsVariant::Segmented => (
                    label_text
                        .flex_1()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM),
                    IconSize::Sm,
                ),
                TabsVariant::Underline => (
                    label_text
                        .flex_shrink(1.0)
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM),
                    IconSize::Md,
                ),
            };
            let item = settle(item, reduced)
                .child(icon(glyph, size).text_color(glyph_color))
                .child(label_text)
                .child(badge.map(|BadgeFn(count)| count_badge(count)));
            match menu {
                Some(MenuFn(items)) => context_menu(item).children(items()).into_element(),
                None => item.into_element(),
            }
        },
    );
    let selection = glass::selection();
    let list = tabs().accessibility_label(move || Some(SharedString::from(nsh_core::t!(label))));
    match variant {
        TabsVariant::Sidebar => {
            let list = list.orientation(Axis::Vertical).gap_0p5();
            let list = if shares_selection() {
                list
            } else {
                list.indicator_style(move |s| {
                    selection(
                        s.left(px(0.0))
                            .right(px(0.0))
                            .rounded(move || theme().radius),
                    )
                })
            };
            list.child(rows)
        }
        TabsVariant::Underline => list
            .orientation(Axis::Horizontal)
            .flex_row()
            .gap_4()
            .px_4()
            .border_b(HAIRLINE)
            .border_color(move || theme().border)
            .indicator_style(|s| {
                s.bottom_0()
                    .mx_1()
                    .h(px(2.0))
                    .bg(move || theme().foreground)
            })
            .child(rows),
        TabsVariant::Segmented => list
            .orientation(Axis::Horizontal)
            .flex_row()
            .self_center()
            .gap_0p5()
            .p(GROUP_INSET)
            .rounded(move || theme().radius)
            .bg(move || theme().muted)
            .indicator_style(|s| {
                s.top(GROUP_INSET)
                    .bottom(GROUP_INSET)
                    .rounded(small_radius)
                    .bg(move || theme().card)
                    .border(HAIRLINE)
                    .border_color(move || theme().border)
            })
            .child(rows),
    }
}

/// The height of a [`filter_bar`]'s chip where fingers press.
const TOUCH_CHIP: Points = px(32.0);

/// One compact filter option inside [`filter_bar`].
pub(crate) struct FilterTab<T> {
    pub(crate) value: T,
    pub(crate) label: &'static str,
    pub(crate) count: Option<Rc<dyn Fn() -> u32>>,
}

/// Content-sized filters at `size` (a toolbar's controls' size, so they
/// read as one strip with the buttons beside them). The short "All" gives
/// the counted filters room; long translations wrap as units rather than
/// separating a label from its count.
pub(crate) fn filter_bar<T: Copy + PartialEq + 'static>(
    items: Vec<FilterTab<T>>,
    size: ButtonSize,
    selected: impl Fn() -> T + Copy + 'static,
    on_select: impl Fn(T) + Copy + 'static,
) -> impl IntoElement {
    let reduced = reduce_motion();
    let filters = items.into_iter().map(
        move |FilterTab {
                  value,
                  label,
                  count,
              }| {
            let active = move || selected() == value;
            let desktop = is_desktop();
            let md = size.drawn() == ButtonSize::Md;
            let item = button().flex_row().items_center().gap_1().selected(active);
            // Where fingers press, a chip is drawn smaller than it presses.
            let item = if desktop {
                item.min_h(size.height())
                    .when(md, |item| item.px_1p5())
                    .when(!md, |item| item.px_2())
                    .rounded(move || theme().radius)
                    .style_when(active, |s| s.bg(move || theme().sidebar_accent))
            } else {
                let chip = item
                    .min_h(TOUCH_CHIP)
                    .hit_slop(touch_slop_across(TOUCH_CHIP))
                    .px_3p5()
                    .rounded_full();
                control(
                    chip,
                    move || {
                        if active() {
                            theme().primary.opacity(0.12)
                        } else {
                            theme().foreground.opacity(0.055)
                        }
                    },
                    move || active().then(|| theme().primary.opacity(0.18)),
                )
            };
            let item = item
                .hover(move |s| {
                    s.bg(move || {
                        if active() {
                            theme().secondary
                        } else {
                            theme().accent
                        }
                    })
                })
                .active(|s| s.bg(move || theme().secondary))
                .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring))
                .on_press(move || on_select(value));
            settle(item, reduced)
                .child(
                    text(tr(label))
                        .when(md, |label| label.text_sm())
                        .when(!md, |label| label.text_xs())
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(move || match (active(), desktop) {
                            (true, true) => theme().foreground,
                            (true, false) => primary_hover(),
                            (false, _) => theme().muted_foreground,
                        }),
                )
                .child(count.map(|count| {
                    let shown = Rc::clone(&count);
                    when(
                        move || shown() > 0,
                        move || {
                            let count = Rc::clone(&count);
                            text(move || SharedString::from(count().to_string()))
                                .text_xs()
                                .tabular_nums()
                                .text_color(move || {
                                    if active() && !desktop {
                                        primary_hover()
                                    } else {
                                        theme().muted_foreground
                                    }
                                })
                        },
                    )
                }))
        },
    );
    view()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap_1()
        .when(!is_desktop(), |bar| bar.gap_2())
        .children(filters)
}
