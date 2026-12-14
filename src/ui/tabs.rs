//! A list of places, exactly one current: a sidebar's mailboxes, the
//! settings' tabs. `nsh_base`'s tab list: one Tab stop, the arrows move
//! between the items and select the one they reach, Space and Return press;
//! each item is a tab named by its label. One selection background slides
//! to the current item natively (a spring; at once with reduced motion).

use std::{hash::Hash, rc::Rc};

use nsh_base::{button, tab, tabs, theme};
use nsh_core::{geometry::Axis, prelude::*};

use super::{
    UiLabel,
    icon::{Icon, IconSize, icon},
    motion::settle,
    pane::{count_badge, unread_value},
    tokens::{HAIRLINE, RING_WIDTH, control_height, touch_slop},
};
use crate::i18n::tr;

/// How a list looks, which follows where it sits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TabsVariant {
    /// A sidebar's column of places: full-width rows, the current one on
    /// the sidebar's selection.
    Sidebar,
    /// A segmented row above the content it switches, centered.
    Segmented,
}

/// The padding between a segmented list's edge and its items: the items'
/// corners are the list's less it, so the two curves stay concentric.
const INSET: f32 = 2.0;

/// Reactive unread count callback with pointer equality so `TabItem` works in `each`.
#[derive(Clone)]
pub(crate) struct BadgeFn(Rc<dyn Fn() -> u32>);

impl PartialEq for BadgeFn {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for BadgeFn {}

/// One item: its value, its glyph, its label, and the optional count at its end.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct TabItem<T> {
    value: T,
    glyph: Icon,
    label: UiLabel,
    badge: Option<BadgeFn>,
}

pub(crate) fn tab_item<T>(value: T, glyph: Icon, label: impl Into<UiLabel>) -> TabItem<T> {
    TabItem {
        value,
        glyph,
        label: label.into(),
        badge: None,
    }
}

impl<T> TabItem<T> {
    /// The unread messages of a sidebar's place (tracked), at the row's
    /// end while there are any; screen readers hear it as the tab's value.
    pub(crate) fn badge(mut self, count: impl Fn() -> u32 + 'static) -> Self {
        self.badge = Some(BadgeFn(Rc::new(count)));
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
                .flex_row()
                .items_center()
                .gap_2()
                .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring));
            let item = match variant {
                TabsVariant::Sidebar => item
                    .min_h(control_height())
                    .ps_2()
                    .pe_2p5()
                    .rounded(move || theme().radius)
                    .hover(|s| s.bg(move || theme().sidebar_accent.opacity(0.6))),
                TabsVariant::Segmented => item
                    .min_h(px(control_height().0 - 2.0 * INSET))
                    .hit_slop(touch_slop(px(control_height().0 - 2.0 * INSET)))
                    .px_2p5()
                    .rounded(move || px((theme().radius.0 - INSET).max(0.0)))
                    .hover(|s| s.bg(move || theme().card.opacity(0.5))),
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
                    TabsVariant::Sidebar => theme().muted_foreground,
                    TabsVariant::Segmented if current() => theme().foreground,
                    TabsVariant::Segmented => theme().muted_foreground,
                }
            };
            let label_color = move || match variant {
                TabsVariant::Sidebar if current() => theme().sidebar_accent_foreground,
                TabsVariant::Sidebar => theme().sidebar_foreground,
                TabsVariant::Segmented if current() => theme().foreground,
                TabsVariant::Segmented => theme().muted_foreground,
            };
            let weight = match variant {
                TabsVariant::Sidebar => FontWeight::NORMAL,
                TabsVariant::Segmented => FontWeight::MEDIUM,
            };
            let label_text = text(move || entry.with(|tab| tab.label.resolve()))
                .flex_1()
                .truncate()
                .font_weight(weight)
                .text_color(label_color);
            let label_text = match variant {
                TabsVariant::Sidebar => label_text.text_sm(),
                TabsVariant::Segmented => label_text.text_xs(),
            };
            settle(item, reduced)
                .child(icon(glyph, IconSize::Sm).text_color(glyph_color))
                .child(label_text)
                .child(badge.map(|BadgeFn(count)| count_badge(count)))
                .into_element()
        },
    );
    let list = tabs().accessibility_label(move || Some(SharedString::from(nsh_core::t!(label))));
    match variant {
        TabsVariant::Sidebar => list
            .orientation(Axis::Vertical)
            .gap_0p5()
            .indicator_style(|s| {
                s.left(px(0.0))
                    .right(px(0.0))
                    .rounded(move || theme().radius)
                    .bg(move || theme().sidebar_accent)
            })
            .child(rows),
        TabsVariant::Segmented => list
            .orientation(Axis::Horizontal)
            .flex_row()
            .self_center()
            .gap_0p5()
            .p(px(INSET))
            .rounded(move || theme().radius)
            .bg(move || theme().muted.opacity(0.85))
            .border(HAIRLINE)
            .border_color(move || theme().border.opacity(0.6))
            .indicator_style(|s| {
                s.top(px(INSET))
                    .bottom(px(INSET))
                    .rounded(move || px((theme().radius.0 - INSET).max(0.0)))
                    .bg(move || theme().card)
                    .border(HAIRLINE)
                    .border_color(move || theme().border.opacity(0.5))
                    .shadow_xs()
            })
            .child(rows),
    }
}

/// One compact filter option inside [`filter_bar`].
pub(crate) struct FilterTab<T> {
    pub(crate) value: T,
    pub(crate) label: &'static str,
    pub(crate) count: Option<Rc<dyn Fn() -> u32>>,
}

/// A filter pill's height: compact with a pointer; where fingers press, the
/// control height less the bar's padding, so the bar is one control tall.
fn pill_height() -> Points {
    if is_desktop() {
        px(22.0)
    } else {
        px(control_height().0 - 2.0 * INSET)
    }
}

/// A compact segmented pill bar (e.g. All / Unread / Starred) above a list.
pub(crate) fn filter_bar<T: Copy + PartialEq + 'static>(
    items: Vec<FilterTab<T>>,
    selected: impl Fn() -> T + Copy + 'static,
    on_select: impl Fn(T) + Copy + 'static,
) -> impl IntoElement {
    let pills: Vec<AnyElement> = items
        .into_iter()
        .map(
            |FilterTab {
                 value,
                 label,
                 count,
             }| {
                let active = move || selected() == value;
                button()
                    .flex_1()
                    .flex_row()
                    .items_center()
                    .justify_center()
                    .gap_1()
                    .min_h(pill_height())
                    .hit_slop(touch_slop(pill_height()))
                    .px_2()
                    .rounded(move || px((theme().radius.0 - 2.0).max(0.0)))
                    .selected(active)
                    .style_when(active, |s| {
                        s.bg(move || theme().card)
                            .border(HAIRLINE)
                            .border_color(move || theme().border.opacity(0.5))
                            .shadow_xs()
                    })
                    .hover(|s| s.bg(move || theme().card.opacity(0.5)))
                    .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring))
                    .on_press(move || on_select(value))
                    .child(
                        text(tr(label))
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .style_when(active, |s| s.font_weight(FontWeight::SEMIBOLD))
                            .text_color(move || {
                                if active() {
                                    theme().foreground
                                } else {
                                    theme().muted_foreground
                                }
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
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(move || theme().muted_foreground)
                            },
                        )
                    }))
                    .into_element()
            },
        )
        .collect();
    view()
        .flex_row()
        .items_center()
        .gap_0p5()
        .p(px(2.0))
        .rounded(move || theme().radius)
        .bg(move || theme().muted.opacity(0.85))
        .border(HAIRLINE)
        .border_color(move || theme().border.opacity(0.6))
        .children(pills)
}
