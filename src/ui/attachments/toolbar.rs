//! Search, category and scope controls.

use nsh_base::{MenuEvent, theme};
use nsh_core::prelude::*;

use super::filters::{filter_button, pick_period, preset_button};
use super::{Action, Controls, Cursor, Direction, Filters, Kind, Period, choices, count_label};
use crate::i18n::tr;
use crate::ui::button::sized_icon_button;
use crate::ui::field::toolbar_search;
use crate::ui::tokens::control_height;
use crate::ui::{self, ButtonSize, GUTTER, Icon, Variant, sized_button};
use crate::ui::{FilterTab, filter_bar};

const KINDS: [(Kind, &str); 5] = [
    (Kind::All, "attachments.all"),
    (Kind::Document, "attachments.documents"),
    (Kind::Image, "attachments.images"),
    (Kind::Archive, "attachments.archives"),
    (Kind::Other, "attachments.other"),
];

/// The page's commands above the list. `found` is how many files match and
/// whether more are still being looked for. Of `popups`, the first holds
/// while the pointer's filter popover is open and the second while a source
/// or period menu is. The third opens the saved filters dialog.
pub(crate) fn toolbar(
    filters: Signal<Filters>,
    found: (Memo<usize>, Memo<bool>),
    act: impl Fn(Action) + Copy + 'static,
    search: ElementRef,
    cursor: Cursor,
    controls: Controls,
    popups: (Signal<bool>, Signal<bool>, Signal<bool>),
) -> impl IntoElement {
    let (count, loading) = found;
    let (filtering, choosing, presets) = popups;
    let follow = move |event: &MenuEvent| {
        if let MenuEvent::OpenChange(open, _) = event {
            choosing.set(*open);
        }
    };
    let search = toolbar_search(
        "attachment-search",
        "attachments.search",
        move || filters.with(|f| f.query.clone()),
        move |next: &str| filters.update(|f| next.clone_into(&mut f.query)),
        search,
    );
    let count_text = move || {
        text(move || count_label(count.get()))
            .text_xs()
            .tabular_nums()
            .text_color(move || theme().muted_foreground)
    };
    let direction = choices(
        "attachments.direction",
        &[
            (Direction::All, "attachments.both"),
            (Direction::Received, "attachments.received"),
            (Direction::Sent, "attachments.sent"),
        ],
        move || filters.with(|f| f.direction),
        move |v| filters.update(|f| f.direction = v),
    )
    .on_open_change(follow);
    let period = choices(
        "attachments.period",
        &[
            (Period::All, "attachments.any_time"),
            (Period::Today, "attachments.today"),
            (Period::Week, "attachments.week"),
            (Period::Month, "attachments.month"),
        ],
        move || filters.with(|f| f.period),
        move |v| filters.update(|f| pick_period(f, v)),
    )
    .on_open_change(follow);
    let refresh = tr("attachments.refresh");
    let bar = view()
        .element_ref(&cursor.beside())
        .flex_shrink_0()
        .px(GUTTER)
        // In the pointer's picker, the dialog title's inset.
        .when(is_desktop() && controls.picker, |v| v.px_5())
        .py_2()
        .gap_1p5();
    if is_desktop() {
        let kinds = ui::choice(
            "attachments.category",
            KINDS
                .into_iter()
                .map(|(kind, key)| ui::option(kind, key))
                .collect(),
            move || filters.with(|f| f.kind),
            move |kind| filters.update(|f| f.kind = kind),
        );
        return bar
            .child(
                view()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(
                        view()
                            .flex_row()
                            .flex_1()
                            .min_w(px(0.0))
                            .items_baseline()
                            .gap_3()
                            // The picker's dialog has its own heading.
                            .child((!controls.picker).then(|| {
                                text(tr("attachments.title"))
                                    .role(AccessibilityRole::Header)
                                    .text_lg()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(move || theme().foreground)
                            }))
                            .child(count_text()),
                    )
                    .child(search)
                    .child(preset_button(presets))
                    .child(
                        ui::header_button(Icon::Refresh, "attachments.refresh", move || {
                            loading.get()
                        })
                        // One height with the search beside it.
                        .min_h(control_height())
                        .min_w(control_height())
                        .test_id("attachment-refresh")
                        .on_press(move || act(Action::Refresh)),
                    ),
            )
            .child(
                view()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(view().flex_1().min_w(px(0.0)).child(kinds))
                    .child(direction)
                    .child(period)
                    .child(filter_button(filters, act, filtering)),
            );
    }
    let chips = KINDS.into_iter().map(|(value, label)| FilterTab {
        value,
        label,
        count: None,
    });
    bar.child(
        view()
            .flex_row()
            .items_center()
            .gap_2()
            .child(search)
            .child(
                sized_icon_button(ButtonSize::Md, Icon::Refresh, refresh)
                    .test_id("attachment-refresh")
                    .on_press(move || act(Action::Refresh)),
            )
            .child((!controls.picker).then(|| {
                dynamic(move || {
                    let selecting = controls.selecting.get();
                    let (id, key) = if selecting {
                        ("attachment-cancel-selection", "attachment_list.cancel")
                    } else {
                        ("attachment-select-mode", "attachment_list.select")
                    };
                    sized_button(Variant::Ghost, ButtonSize::Sm, tr(key))
                        .test_id(id)
                        .on_press(move || controls.selecting.set(!selecting))
                })
            })),
    )
    .child(
        view()
            .child(
                scroll().horizontal().w_full().h(control_height()).child(
                    view()
                        .min_h(control_height())
                        .justify_center()
                        .child(filter_bar(
                            chips.collect(),
                            ButtonSize::Md,
                            move || filters.with(|f| f.kind),
                            move |kind| filters.update(|f| f.kind = kind),
                        )),
                ),
            )
            .child(
                view()
                    .flex_row()
                    .items_center()
                    .flex_wrap()
                    .gap_2()
                    .child(direction)
                    .child(period)
                    .child(count_text()),
            ),
    )
}
