//! The sidebar: the small month over the calendars, which are shown or
//! hidden there; the person's own are named, colored and deleted.

use std::rc::Rc;

use fluxmail_proto::{Calendar, CalendarId, CalendarKind, KeywordHue};
use nsh_core::prelude::*;

use super::{Planner, navigator::navigator};
use crate::{
    i18n::tr,
    store::{Message, Store},
    ui::{self, ButtonSize, Icon, ModalPlacement, Variant},
};

/// A calendar being named and colored; `id` is `None` for a new one.
#[derive(Clone, PartialEq)]
pub(super) struct EditCalendar {
    id: Option<CalendarId>,
    name: String,
    color: KeywordHue,
    enabled: bool,
}

pub(super) fn sidebar(planner: Planner) -> impl IntoElement {
    let store = planner.store;
    let of = move |kind: CalendarKind| {
        planner.calendars.with(|calendars| {
            calendars
                .iter()
                .filter(|calendar| calendar.kind == kind)
                .cloned()
                .collect::<Vec<_>>()
        })
    };
    let add =
        ui::header_button(Icon::Plus, "calendar.new_calendar", || false).on_press(move || {
            planner.calendar_editor.set(Some(Rc::new(EditCalendar {
                id: None,
                name: String::new(),
                color: KeywordHue::Green,
                enabled: true,
            })));
        });
    // Keep the desktop drop targets in sight. In the phone's date picker,
    // the month must scroll away to reach the calendars in landscape.
    let small_month = view().flex_shrink(0.0).px_2().child(navigator(planner));
    let (fixed, scrolling) = if untracked(ui::is_cramped) {
        (None, Some(small_month))
    } else {
        (Some(small_month), None)
    };
    let panel = scroll().flex_1().min_h(px(0.0)).child(scrolling);
    let calendars = panel.child(
        view()
            .px_2()
            .pb_3()
            .gap_0p5()
            .child(
                view()
                    .py_2()
                    .gap_0p5()
                    .child(super::team::offer_button(planner))
                    .child(super::daily::button(planner)),
            )
            .child(ui::sidebar_heading(
                tr("calendar.mine"),
                Some(add.into_element()),
            ))
            .child(each(
                move || of(CalendarKind::Local),
                |calendar: &Calendar| calendar.id,
                move |calendar, _| {
                    let name = move || calendar.with(|calendar| calendar.name.clone());
                    let last = move || of(CalendarKind::Local).len() <= 1;
                    view()
                        .flex_row()
                        .items_center()
                        .gap_1()
                        .child(toggle(store, calendar).flex_1().min_w(px(0.0)))
                        .child(
                            planner
                                .menu(ui::trailing_menu(ui::menu_trigger(
                                    ButtonSize::Xs,
                                    Icon::More,
                                    move || nsh_core::t!("calendar.actions", name = name()),
                                )))
                                .child(ui::menu_item(
                                    None,
                                    tr("calendar.edit_calendar"),
                                    move || {
                                        let calendar = calendar.get_untracked();
                                        planner.calendar_editor.set(Some(Rc::new(EditCalendar {
                                            id: Some(calendar.id),
                                            name: calendar.name,
                                            color: calendar.color,
                                            enabled: calendar.enabled,
                                        })));
                                    },
                                ))
                                .child(ui::menu_item(
                                    Some(Icon::Plus),
                                    tr("calendar.file.import"),
                                    move || super::files::import(planner, calendar.get_untracked()),
                                ))
                                .child(ui::menu_item(
                                    None,
                                    tr("calendar.schedule.open"),
                                    move || {
                                        super::files::schedule::named(
                                            planner,
                                            calendar.get_untracked(),
                                        )
                                    },
                                ))
                                .child(super::files::can_save().then(|| {
                                    ui::menu_item(
                                        Some(Icon::Download),
                                        tr("calendar.file.export"),
                                        move || {
                                            super::files::export(
                                                store,
                                                calendar.get_untracked().id,
                                                None,
                                            )
                                        },
                                    )
                                }))
                                .child(
                                    ui::danger_menu_item(
                                        Some(Icon::Trash),
                                        tr("calendar.delete_calendar"),
                                        move || delete(store, calendar.get_untracked()),
                                    )
                                    .disabled(last),
                                ),
                        )
                },
            ))
            .child(when(
                move || !of(CalendarKind::Invitations).is_empty(),
                move || ui::sidebar_heading(tr("calendar.invitations"), None),
            ))
            .child(each(
                move || of(CalendarKind::Invitations),
                |calendar: &Calendar| calendar.id,
                move |calendar, _| toggle(store, calendar),
            )),
    );
    view().flex_1().min_h(px(0.0)).child(fixed).child(calendars)
}

fn toggle(store: Store, calendar: ReadSignal<Calendar>) -> nsh_base::SwitchElement {
    ui::color_switch_row(
        move || calendar.with(|calendar| calendar.name.clone()),
        move || ui::hue_color(calendar.with(|calendar| calendar.color)),
        move || calendar.with(|calendar| calendar.enabled),
        move |enabled| {
            let calendar = calendar.get_untracked();
            store.run_operation(async move {
                let saved = store
                    .save_calendar(Some(calendar.id), calendar.name, calendar.color, enabled)
                    .await;
                if let Err(error) = saved {
                    store.report("calendar.save_calendar_failed", error);
                }
            });
        },
    )
}

fn delete(store: Store, calendar: Calendar) {
    store.run_operation(async move {
        let confirmed = ui::confirm_destructive(
            nsh_core::t!("calendar.delete_calendar_title", name = &calendar.name),
            "calendar.delete_calendar_hint",
            "calendar.delete_calendar_action",
        )
        .await;
        let result = match confirmed {
            Ok(true) => store.delete_calendar(calendar.id).await,
            Ok(false) => return,
            Err(error) => Err(error),
        };
        if let Err(error) = result {
            store.report("calendar.delete_calendar_failed", error);
        }
    });
}

pub(super) fn overlay(planner: Planner) -> impl IntoElement {
    dynamic(move || {
        planner
            .calendar_editor
            .get()
            .map(|edit| untracked(|| dialog(planner, edit)))
    })
}

fn dialog(planner: Planner, edit: Rc<EditCalendar>) -> impl IntoElement {
    let store = planner.store;
    let owner = Owner::current();
    let (id, enabled) = (edit.id, edit.enabled);
    let name = signal(edit.name.clone());
    let color = signal(edit.color);
    let saving = signal(false);
    let failure = signal(None::<Message>);
    let title = tr(if id.is_some() {
        "calendar.edit_calendar_title"
    } else {
        "calendar.new_calendar"
    });
    let close = move || {
        if !saving.get_untracked() {
            planner.calendar_editor.set(None);
        }
    };
    let blank = move || name.with(|name| name.trim().is_empty());
    let save = move || {
        if saving.get_untracked() || untracked(blank) {
            return;
        }
        batch(|| {
            failure.set(None);
            saving.set(true);
        });
        let (name, color) = (name.get_untracked(), color.get_untracked());
        store.run_operation(async move {
            let saved = store.save_calendar(id, name, color, enabled).await;
            if !owner.is_live() {
                if let Err(error) = saved {
                    store.report("calendar.save_calendar_failed", error);
                }
                return;
            }
            batch(|| {
                saving.set(false);
                match saved {
                    Ok(()) => planner.calendar_editor.set(None),
                    Err(error) => failure.set(Some(error)),
                }
            });
        });
    };
    ui::modal(
        title,
        ui::DIALOG_WIDTH,
        ModalPlacement::Center,
        close,
        view()
            .child(ui::dialog_title(title, close))
            .child(
                ui::dialog_body()
                    .gap_4()
                    .child(
                        ui::text_field("calendar.calendar_name", name)
                            .auto_focus()
                            .disabled(move || saving.get())
                            .on_submit(save),
                    )
                    .child(
                        view()
                            .gap_1()
                            .child(ui::caption(tr("mail.tag.color")))
                            .child(ui::hue_swatches(
                                "mail.tag.color",
                                move || color.get(),
                                move || saving.get(),
                                move |hue| color.set(hue),
                            )),
                    )
                    .child(when(
                        move || failure.with(Option::is_some),
                        move || {
                            ui::inline_error(move || {
                                failure.with(|error| {
                                    error.as_ref().map_or_else(String::new, Message::text)
                                })
                            })
                        },
                    )),
            )
            .child(ui::dialog_footer(
                view()
                    .flex_1()
                    .flex_row()
                    .justify_end()
                    .gap_2()
                    .child(
                        ui::button(Variant::Outline, tr("common.cancel"))
                            .disabled(move || saving.get())
                            .on_press(close),
                    )
                    .child(
                        ui::button(Variant::Primary, tr("calendar.save_calendar"))
                            .busy(move || saving.get())
                            .disabled(move || saving.get() || blank())
                            .on_press(save),
                    ),
            )),
    )
}
