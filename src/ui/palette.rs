//! The command palette: a search field over every command, grouped, with
//! each command's shortcut at its row's end. `nsh_base`'s command list in
//! the app's dialog near the top of the window: typing filters, the arrows
//! move the highlight, Return runs the highlighted command, Escape clears
//! the query and then closes.

use std::rc::Rc;

use nsh_base::{CommandEntry, CommandGroup, CommandItem, command, theme};
use nsh_core::{element::StyleRefinement, prelude::*};

use super::{
    dialog::{ModalPlacement, modal},
    icon::{Icon, IconSize, icon},
    tokens::{HAIRLINE, PALETTE_LIST_HEIGHT, PALETTE_WIDTH, row_height, small_radius},
};

/// A command as the palette lists it. Texts are translated already.
pub(crate) struct PaletteItem {
    /// What [`palette`]'s `on_select` gets back.
    pub(crate) id: String,
    pub(crate) label: String,
    /// The heading of its group; neighbours of one group form a section.
    pub(crate) group: String,
    /// Its chord in `keymap` notation, shown as the platform writes it.
    pub(crate) shortcut: Option<&'static str>,
    /// A choice of a set that holds now (the theme in use).
    pub(crate) checked: bool,
}

/// The palette over the window, listing `items` (tracked: they follow the
/// language and what applies now). `on_select` gets the id of the command
/// chosen and the palette closes; Escape on an empty query, or a press
/// outside, runs `on_close`.
pub(crate) fn palette(
    name: impl Fn() -> String + 'static,
    placeholder: impl Fn() -> String + 'static,
    empty: impl Fn() -> String + 'static,
    items: impl Fn() -> Vec<PaletteItem> + 'static,
    on_select: impl Fn(&str) + 'static,
    on_close: impl Fn() + 'static,
) -> impl IntoElement {
    let name: Rc<dyn Fn() -> String> = Rc::new(name);
    let on_close: Rc<dyn Fn()> = Rc::new(on_close);
    let cancel = Rc::clone(&on_close);
    let chosen = Rc::clone(&on_close);
    let list_name = Rc::clone(&name);
    let list = command()
        .items(move || {
            items()
                .into_iter()
                .map(|item| {
                    let entry = CommandItem::new(item.id, item.label)
                        .group(item.group)
                        .checked(item.checked);
                    match item.shortcut {
                        Some(keys) => entry.shortcut(keys),
                        None => entry,
                    }
                })
                .collect::<Vec<_>>()
        })
        .auto_focus(true)
        .accessibility_label(move || Some(SharedString::from(list_name())))
        .placeholder(move || Some(SharedString::from(placeholder())))
        .search_bar_style(|s: StyleRefinement| {
            s.flex_row()
                .items_center()
                .gap_2()
                .px_4()
                .py_3()
                .border_b(HAIRLINE)
                .border_color(move || theme().border)
        })
        .search_prefix(
            icon(Icon::Search, IconSize::Md).text_color(move || theme().muted_foreground),
        )
        .search_style(|s: StyleRefinement| {
            s.flex_1()
                .text_base()
                .text_color(move || theme().popover_foreground)
        })
        .list_style(|s: StyleRefinement| s.max_h(PALETTE_LIST_HEIGHT).p_1())
        .item_style(|s: StyleRefinement| {
            s.flex_row()
                .items_center()
                .gap_2()
                .min_h(row_height())
                .px_3()
                .rounded(small_radius)
                .text_color(move || theme().popover_foreground)
        })
        // The highlighted row (`focus:`, the keys' or the pointer's) takes
        // the accent wash; parts take state styles as classes only.
        .item_class(Some(SharedString::from("focus:bg-accent active:bg-accent")))
        .group_style(|s: StyleRefinement| {
            s.px_3()
                .pt_2()
                .pb_1()
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(move || theme().muted_foreground)
        })
        .separator_style(|s: StyleRefinement| s.h(HAIRLINE).my_1().bg(move || theme().border))
        .render_group(|group: &CommandGroup| text(group.heading.clone()))
        .render_item(|entry: &CommandEntry| {
            view()
                .flex_1()
                .flex_row()
                .items_center()
                .gap_2()
                .child(text(entry.label.clone()).flex_1().truncate().text_sm())
                .child(entry.checked.then(|| {
                    icon(Icon::Check, IconSize::Md).text_color(move || theme().muted_foreground)
                }))
                .child(entry.shortcut_label.clone().map(|keys| {
                    text(keys)
                        .text_xs()
                        .tabular_nums()
                        .text_color(move || theme().muted_foreground)
                }))
        })
        .empty(
            text(empty)
                .p_6()
                .text_center()
                .text_sm()
                .text_color(move || theme().muted_foreground),
        )
        .on_select(move |id: &SharedString| {
            chosen();
            on_select(id);
        })
        .on_cancel(move || cancel());
    let close = Rc::clone(&on_close);
    modal(
        move || name(),
        PALETTE_WIDTH,
        ModalPlacement::Top,
        move || close(),
        list,
    )
}
