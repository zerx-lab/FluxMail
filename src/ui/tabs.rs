//! A list of places, exactly one current: a sidebar's mailboxes, the
//! settings' tabs. `nsh_base`'s tab list: one Tab stop, the arrows move
//! between the items and select the one they reach, Space and Return press;
//! each item is a tab named by its label. One selection background slides
//! to the current item natively (a spring; at once with reduced motion).

use std::rc::Rc;

use nsh_base::{tab, tabs, theme};
use nsh_core::{geometry::Axis, prelude::*};

use super::{
    icon::{Icon, IconSize, icon},
    motion::settle,
    tokens::{RING_WIDTH, control_height},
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
const INSET: f32 = 4.0;

/// One item: its value, its glyph, and its label's key.
pub(crate) struct TabItem<T> {
    value: T,
    glyph: Icon,
    label: &'static str,
}

pub(crate) fn tab_item<T>(value: T, glyph: Icon, label: &'static str) -> TabItem<T> {
    TabItem {
        value,
        glyph,
        label,
    }
}

/// A list of `items` named by the translation of `label` for screen
/// readers. The caller owns the value: `selected` reads it, `on_select` sets
/// the one the person moved to.
pub(crate) fn tab_list<T: Copy + PartialEq + 'static>(
    variant: TabsVariant,
    label: &'static str,
    items: Vec<TabItem<T>>,
    selected: impl Fn() -> T + 'static,
    on_select: impl Fn(T) + 'static,
) -> impl IntoElement {
    let selected: Rc<dyn Fn() -> T> = Rc::new(selected);
    let on_select: Rc<dyn Fn(T)> = Rc::new(on_select);
    let reduced = reduce_motion();
    let items: Vec<AnyElement> = items
        .into_iter()
        .map(
            |TabItem {
                 value,
                 glyph,
                 label,
             }| {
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
                        .px_2()
                        .rounded(move || theme().radius)
                        .hover(|s| s.bg(move || theme().sidebar_accent.opacity(0.5))),
                    TabsVariant::Segmented => item
                        .min_h(px(control_height().0 - 2.0 * INSET))
                        .px_3()
                        .rounded(move || px((theme().radius.0 - INSET).max(0.0)))
                        .hover(|s| s.bg(move || theme().background.opacity(0.5))),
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
                settle(item, reduced)
                    .child(icon(glyph, IconSize::Md).text_color(glyph_color))
                    .child(
                        text(tr(label))
                            .flex_1()
                            .truncate()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(label_color),
                    )
                    .into_element()
            },
        )
        .collect();
    let list = tabs().accessibility_label(move || Some(SharedString::from(nsh_core::t!(label))));
    match variant {
        TabsVariant::Sidebar => list
            .orientation(Axis::Vertical)
            .indicator_style(|s| {
                s.left(px(0.0))
                    .right(px(0.0))
                    .rounded(move || theme().radius)
                    .bg(move || theme().sidebar_accent)
            })
            .children(items),
        TabsVariant::Segmented => list
            .orientation(Axis::Horizontal)
            .flex_row()
            .self_center()
            .gap_1()
            .p(px(INSET))
            .rounded(move || theme().radius)
            .bg(move || theme().muted)
            .indicator_style(|s| {
                s.top(px(INSET))
                    .bottom(px(INSET))
                    .rounded(move || px((theme().radius.0 - INSET).max(0.0)))
                    .bg(move || theme().background)
                    .shadow_sm()
            })
            .children(items),
    }
}
