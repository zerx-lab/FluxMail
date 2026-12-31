//! A phone uses the month navigator in a sheet. Agenda and single-day
//! hours keep the time and the title readable on narrow screens.

use super::{Period, Planner, manage, period_menu};
use crate::{
    i18n::tr,
    ui::{self, ButtonSize, Icon, Variant},
};
use nsh_core::prelude::*;

pub(super) fn period(request: Period) -> Period {
    if ui::is_cramped() && request != Period::Day {
        Period::Agenda
    } else {
        request
    }
}

pub(super) fn toolbar(planner: Planner) -> impl IntoElement {
    let open = move || {
        planner.put_away();
        planner.browsing.set(true);
    };
    view()
        .gap_1()
        .px_2()
        .py_1()
        .child(
            view()
                .flex_row()
                .items_center()
                .gap_1()
                .child(
                    ui::icon_button(Icon::ChevronLeft, "calendar.period.previous")
                        .on_press(move || planner.step(-1)),
                )
                .child(
                    view().flex_1().min_w(px(0.0)).items_center().child(
                        ui::caption(move || planner.period.get().title(planner.anchor.get()))
                            .truncate(),
                    ),
                )
                .child(
                    ui::icon_button(Icon::ChevronRight, "calendar.period.next")
                        .on_press(move || planner.step(1)),
                ),
        )
        .child(
            view()
                .flex_row()
                .items_center()
                .gap_1()
                .child(period_menu(planner))
                .child(
                    ui::sized_button(Variant::Ghost, ButtonSize::Sm, tr("calendar.today"))
                        .on_press(move || planner.show_today()),
                )
                .child(view().flex_1())
                .child(ui::icon_button(Icon::Calendar, "calendar.browse").on_press(open))
                .child(
                    ui::icon_button(Icon::Search, "calendar.find").on_press(move || planner.find()),
                )
                .child(
                    ui::sized_primary_icon_button(
                        ButtonSize::Md,
                        Icon::Plus,
                        tr("calendar.new_event"),
                    )
                    .on_press(move || planner.create()),
                ),
        )
}

pub(super) fn browse(planner: Planner) -> impl IntoElement {
    ui::defer_form_sync();
    let close = move || planner.browsing.set(false);
    let body = view()
        .min_h(px(0.0))
        .style_when(ui::is_compact, |s| s.flex_1())
        .style_when(
            || !ui::is_compact(),
            |s| s.h(move || px((window().height.0 - 48.0).clamp(0.0, 610.0))),
        )
        .child(ui::dialog_header(tr("calendar.browse"), close))
        .child(manage::sidebar(planner));
    ui::modal(
        tr("calendar.browse"),
        px(400.0),
        ui::ModalPlacement::Adaptive,
        close,
        body,
    )
}
