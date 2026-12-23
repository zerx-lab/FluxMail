//! Search, category and scope controls.

use nsh_base::{input, theme};
use nsh_core::prelude::*;

use super::{Action, Controls, Cursor, Direction, Filters, Kind, Period, choices, count_label};
use crate::i18n::tr;
use crate::ui::button::sized_icon_button;
use crate::ui::field::touch_search_frame;
use crate::ui::kbd::kbd;
use crate::ui::tokens::{RING_WIDTH, control_height};
use crate::ui::tooltip::tip;
use crate::ui::{ButtonSize, GUTTER, HAIRLINE, Icon, IconSize, Variant, icon, sized_button};
use crate::ui::{FilterTab, filter_bar};

fn search_box(filters: Signal<Filters>, search: ElementRef) -> View {
    let label = tr("attachments.search");
    let frame = view()
        .flex_1()
        .min_w(px(0.0))
        .flex_row()
        .items_center()
        .gap_2()
        .min_h(control_height());
    let frame = if is_desktop() {
        frame
            .max_w(px(420.0))
            .ps_2p5()
            .pe_1()
            .rounded(move || theme().radius)
            .bg(move || theme().card)
            .border(HAIRLINE)
            .border_color(move || theme().input)
            .focus_within(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring))
    } else {
        touch_search_frame(frame)
    };
    frame
        .child(icon(Icon::Search, IconSize::Md).text_color(move || theme().muted_foreground))
        .child(
            input()
                .test_id("attachment-search")
                .element_ref(&search)
                .label(label)
                .placeholder(label)
                .flex_1()
                .min_w(px(0.0))
                .self_stretch()
                .value(move || filters.with(|f| f.query.clone()))
                .on_change(move |s: &str| filters.update(|f| s.clone_into(&mut f.query)))
                .auto_correct(false)
                .text_sm()
                .text_color(move || theme().foreground)
                .placeholder_color(move || color(theme().muted_foreground)),
        )
        .child(when(
            move || filters.with(|f| !f.query.is_empty()),
            move || {
                sized_icon_button(ButtonSize::Xs, Icon::Close, tr("mail.clear_search")).on_press(
                    move || {
                        filters.update(|f| f.query.clear());
                        search.focus();
                    },
                )
            },
        ))
        .child(is_desktop().then(|| kbd(key_label("mod+f"))))
}

pub(crate) fn toolbar(
    filters: Signal<Filters>,
    count: Memo<usize>,
    act: impl Fn(Action) + Copy + 'static,
    search: ElementRef,
    cursor: Cursor,
    controls: Controls,
) -> impl IntoElement {
    let desktop = is_desktop();
    let kinds = [
        (Kind::All, "attachments.all"),
        (Kind::Document, "attachments.documents"),
        (Kind::Image, "attachments.images"),
        (Kind::Archive, "attachments.archives"),
        (Kind::Other, "attachments.other"),
    ];
    let kinds = if desktop {
        view()
            .flex_row()
            .items_center()
            .gap_1()
            .children(kinds.into_iter().map(move |(kind, key)| {
                let active = move || filters.with(|f| f.kind == kind);
                sized_button(Variant::Ghost, ButtonSize::Sm, tr(key))
                    .px_2()
                    .selected(active)
                    .style_when(active, |s| s.bg(move || theme().sidebar_accent))
                    .on_press(move || filters.update(|f| f.kind = kind))
            }))
            .into_element()
    } else {
        let chips = kinds.into_iter().map(|(value, label)| FilterTab {
            value,
            label,
            count: None,
        });
        scroll()
            .horizontal()
            .w_full()
            .h(control_height())
            .child(
                view()
                    .min_h(control_height())
                    .justify_center()
                    .child(filter_bar(
                        chips.collect(),
                        ButtonSize::Md,
                        move || filters.with(|f| f.kind),
                        move |kind| filters.update(|f| f.kind = kind),
                    )),
            )
            .into_element()
    };
    let count_text = move || {
        text(move || count_label(count.get()))
            .text_xs()
            .tabular_nums()
            .text_color(move || theme().muted_foreground)
    };
    let refresh = tr("attachments.refresh");
    view()
        .element_ref(&cursor.beside())
        .flex_shrink_0()
        .px(GUTTER)
        .py_2()
        .gap_1p5()
        .child(
            view()
                .flex_row()
                .items_center()
                .gap_2()
                .child(desktop.then(|| {
                    view()
                        .flex_row()
                        .flex_1()
                        .items_center()
                        .gap_3()
                        .child(
                            text(tr("attachments.title"))
                                .role(AccessibilityRole::Header)
                                .text_lg()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(move || theme().foreground),
                        )
                        .child(count_text())
                }))
                .child(search_box(filters, search))
                .child(
                    sized_icon_button(ButtonSize::Md, Icon::Refresh, refresh)
                        .test_id("attachment-refresh")
                        .when(desktop, |b| b.tooltip(tip(refresh, Placement::Bottom)))
                        .on_press(move || act(Action::Refresh)),
                )
                .child((!desktop && !controls.picker).then(|| {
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
                .when(desktop, |v| {
                    v.flex_row().items_center().justify_between().gap_2()
                })
                .child(kinds)
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .flex_wrap()
                        .gap_2()
                        .child(choices(
                            "attachments.direction",
                            &[
                                (Direction::All, "attachments.both"),
                                (Direction::Received, "attachments.received"),
                                (Direction::Sent, "attachments.sent"),
                            ],
                            move || filters.with(|f| f.direction),
                            move |v| filters.update(|f| f.direction = v),
                        ))
                        .child(choices(
                            "attachments.period",
                            &[
                                (Period::All, "attachments.any_time"),
                                (Period::Today, "attachments.today"),
                                (Period::Week, "attachments.week"),
                                (Period::Month, "attachments.month"),
                            ],
                            move || filters.with(|f| f.period),
                            move |v| filters.update(|f| f.period = v),
                        ))
                        .child((!desktop).then(count_text)),
                ),
        )
}
