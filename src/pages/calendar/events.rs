//! What every drawing of an event shares: what it says, how it stands out,
//! and what a press, a drag and the menu at the pointer do.

use std::rc::Rc;

use fluxmail_proto::{CalendarOccurrence, ParticipationStatus};
use jiff::civil::Date;
use nsh_base::ContextMenuElement;
use nsh_core::prelude::*;

use super::{
    Planner,
    drags::Hold,
    editor::{Scope, reuse},
    layout::Bar,
    model::{self, Entry},
    moves,
    peek::Peek,
};
use crate::{
    i18n::tr,
    ui::{self, CardPlace, EventLook, EventText, Icon, Stand},
};

/// The hours of `entry` on a list of the events of `date`: how far one of
/// several days is, else the hours in full.
fn hours_on(entry: &Entry, date: Date) -> String {
    match entry.progress(date) {
        Some((day, days)) => nsh_core::t!("calendar.day_of", day = day, days = days),
        None => entry.when().text(),
    }
}

/// Whether the person goes to `event` (tracked): what is theirs, and what
/// nobody asked them about, they go to.
fn stand(planner: Planner, event: &CalendarOccurrence) -> Stand {
    match planner.answer(event) {
        Some(ParticipationStatus::NeedsAction) => Stand::Asked,
        Some(ParticipationStatus::Tentative) => Stand::Maybe,
        Some(ParticipationStatus::Declined) => Stand::Declined,
        Some(ParticipationStatus::Accepted | ParticipationStatus::Delegated) | None => Stand::Going,
    }
}

/// What screen readers hear for an event: its hours, title, place and
/// calendar, the answer where it may not be gone to, and at last its day,
/// which tells the events of a series apart.
fn spoken(planner: Planner, entry: &Entry) -> String {
    let event = &entry.event;
    let mut parts = vec![entry.when().text(), moves::titled(&event.summary)];
    parts.extend(
        event
            .location
            .clone()
            .filter(|place| !place.trim().is_empty()),
    );
    parts.extend(
        planner
            .calendar(event.calendar)
            .map(|calendar| calendar.name),
    );
    if let Some(reply) = planner.pending_reply(event) {
        if event.recurring {
            parts.push(nsh_core::t!(if reply.reply.recurrence_id.is_some() {
                "calendar.reply.one"
            } else {
                "calendar.reply.series"
            }));
        }
        parts.push(crate::pages::reply_status(&reply));
    } else if stand(planner, event) != Stand::Going {
        parts.extend(
            planner
                .answer(event)
                .map(|status| nsh_core::t!(moves::status_key(status))),
        );
    }
    let last = entry.last_line();
    parts.push(if entry.first == last {
        model::day_title(last)
    } else {
        model::days_title(entry.first, last)
    });
    parts.join(", ")
}

/// What a drawing of `entry` (tracked) says; `listed` is the day whose list
/// it is on, which gives its hours the room to be said in full.
pub(super) fn text(
    planner: Planner,
    entry: impl Fn() -> Rc<Entry> + 'static,
    listed: Option<Date>,
) -> Memo<EventText> {
    computed(move || {
        let entry = entry();
        let when = entry.when();
        let (start, hours) = if when.all_day {
            (String::new(), nsh_core::t!("calendar.all_day"))
        } else {
            (
                ui::brief_time(when.start),
                ui::brief_range(when.start, when.end),
            )
        };
        EventText {
            title: moves::titled(&entry.event.summary).into(),
            start: start.into(),
            hours: listed.map_or(hours, |date| hours_on(&entry, date)).into(),
            place: entry.event.location.clone().unwrap_or_default().into(),
            name: spoken(planner, &entry).into(),
            color: planner.color(entry.event.calendar),
        }
    })
}

/// How a drawing of `entry` (tracked) stands out.
pub(super) fn look(planner: Planner, entry: impl Fn() -> Rc<Entry> + 'static) -> Memo<EventLook> {
    computed(move || {
        let entry = entry();
        let key = entry.key();
        EventLook {
            stand: stand(planner, &entry.event),
            past: planner.is_over(entry.when()),
            open: planner.peeks.shows(key),
            lifted: planner.drags.lifts(key),
        }
    })
}

/// Whether the event can be changed here: not one that follows mail.
pub(super) fn movable(planner: Planner, entry: &Entry) -> bool {
    planner
        .calendar(entry.event.calendar)
        .is_some_and(|calendar| !calendar.read_only)
}

/// `drawing` of `entry` (tracked) with a menu at the pointer, which does what
/// its card does.
pub(super) fn with_menu(
    planner: Planner,
    entry: impl Fn() -> Rc<Entry> + Copy + 'static,
    drawing: impl IntoElement,
) -> ContextMenuElement {
    let idle = move || planner.calendar(entry().event.calendar).is_none();
    planner
        .context_menu(ui::context_menu(drawing))
        .disabled(idle)
        .child(dynamic(move || {
            let entry = entry();
            untracked(|| {
                if movable(planner, &entry) {
                    own_items(planner, &entry.event)
                } else {
                    mail_items(planner, &entry.event)
                }
            })
        }))
}

fn reuse_item(planner: Planner, event: &Rc<CalendarOccurrence>) -> nsh_base::MenuItemElement {
    let event = Rc::clone(event);
    ui::menu_item(Some(Icon::Copy), tr("calendar.reuse.action"), move || {
        reuse::open(planner, &event);
    })
}

/// The menu of an event of the person's own.
fn own_items(planner: Planner, event: &Rc<CalendarOccurrence>) -> View {
    let deletes = |key: &'static str, glyph: Option<Icon>, scope: Scope| {
        let event = Rc::clone(event);
        ui::danger_menu_item(glyph, tr(key), move || {
            moves::delete(planner, Rc::clone(&event), scope);
        })
    };
    let edited = Rc::clone(event);
    let linked = Rc::clone(event);
    let (calendar, id) = (event.calendar, event.event);
    let items = view()
        .child(ui::menu_item(
            Some(Icon::Pencil),
            tr("calendar.edit_event"),
            move || {
                planner.put_away();
                planner.open(Rc::clone(&edited));
            },
        ))
        .child(reuse_item(planner, event))
        .child(super::team::menu_item(planner, event))
        .child(super::team::invite_item(planner, event))
        .child(super::team::share_item(planner, event))
        .child(event.message.map(|message| {
            ui::menu_item(Some(Icon::MailOpen), tr("calendar.open_mail"), move || {
                moves::open_mail(planner, message, &linked)
            })
        }))
        .child(super::followup::item(planner, event))
        .child(super::files::can_save().then(|| {
            ui::menu_item(
                Some(Icon::Download),
                tr(if event.recurring {
                    "calendar.file.series"
                } else {
                    "calendar.file.event"
                }),
                move || super::files::export(planner.store, calendar, Some(id)),
            )
        }))
        .child(ui::menu_separator());
    if event.recurring {
        items
            .child(deletes(
                "calendar.delete_occurrence",
                Some(Icon::Trash),
                Scope::Occurrence,
            ))
            .child(deletes("calendar.delete_series", None, Scope::Series))
    } else {
        items.child(deletes("calendar.delete", Some(Icon::Trash), Scope::Series))
    }
}

/// The menu of an event that follows mail: its message, the answers where
/// the person is asked for one, and deleting it.
fn mail_items(planner: Planner, event: &Rc<CalendarOccurrence>) -> View {
    let store = planner.store;
    let current = planner.calendar_guard(event.calendar);
    let deleted = Rc::clone(event);
    let delete = ui::danger_menu_item(Some(Icon::Trash), tr("calendar.delete"), move || {
        if current() {
            moves::discard(planner, Rc::clone(&deleted));
        }
    });
    let Some(message) = event.message else {
        return view()
            .child(reuse_item(planner, event))
            .child(super::team::menu_item(planner, event))
            .child(super::team::share_item(planner, event))
            .child(ui::menu_separator())
            .child(delete);
    };
    let opened = Rc::clone(event);
    let items = view()
        .child(ui::menu_item(
            Some(Icon::MailOpen),
            tr("calendar.open_mail"),
            move || {
                if current() {
                    moves::open_mail(planner, message, &opened);
                }
            },
        ))
        .child(super::followup::item(planner, event))
        .child(reuse_item(planner, event))
        .child(super::team::menu_item(planner, event))
        .child(super::team::share_item(planner, event));
    let Some(given) = planner.answer(event) else {
        return items.child(ui::menu_separator()).child(delete);
    };
    let pending = {
        let event = Rc::clone(event);
        computed(move || planner.pending_reply(&event))
    };
    let offered = Rc::clone(event);
    items
        .child(ui::menu_separator())
        .children(moves::ANSWERS.into_iter().map(move |(response, key)| {
            let chosen = move || {
                pending.with(|queued| {
                    queued.as_ref().map_or(given == response.into(), |item| {
                        item.reply.response == response
                    })
                })
            };
            let offered = Rc::clone(&offered);
            ui::check_menu_item(tr(key), chosen, move || {
                if current() && !untracked(chosen) {
                    let occurrence = Rc::clone(&offered);
                    store.run_operation(async move {
                        moves::answer(planner, occurrence, response, current).await;
                    });
                }
            })
            .disabled(move || {
                pending.with(|queued| queued.as_ref().is_some_and(|item| !item.can_replace()))
            })
        }))
        .child(ui::menu_separator())
        .child(delete)
}

/// What a press on a drawing of `entry` does: opens its card at `anchor`,
/// or leaves it closed where the same press closed it.
pub(super) fn opens(
    planner: Planner,
    entry: impl Fn() -> Rc<Entry> + Copy + 'static,
    anchor: ElementRef,
    place: impl Fn() -> CardPlace + Copy + 'static,
) -> impl Fn(&PressEvent) + Copy + 'static {
    move |press| {
        let entry = untracked(entry);
        let keyboard = press.clicks == 0;
        if keyboard || !planner.peeks.toggled(entry.key()) {
            planner.open_card(Peek::Event(entry), anchor, untracked(place), keyboard);
        }
    }
}

/// `drawing` of `entry`, at `anchor`, opens its card when pressed, and is
/// dragged where the event can change; `grabbed` says what a press holds of
/// it.
pub(super) fn wire(
    planner: Planner,
    entry: impl Fn() -> Rc<Entry> + Copy + 'static,
    text: Memo<EventText>,
    (anchor, place): (ElementRef, impl Fn() -> CardPlace + Copy + 'static),
    drawing: View,
    grabbed: impl Fn(&PressEvent) -> Hold + 'static,
) -> View {
    cleanup(move || planner.peeks.forget(anchor));
    let drawing = drawing
        .element_ref(&anchor)
        .on_press(opens(planner, entry, anchor, place));
    if !untracked(|| movable(planner, &entry())) {
        return drawing;
    }
    let carried = move || planner.drags.carries(entry().key());
    ui::draggable(
        drawing.on_press_down(move |press: &PressEvent| planner.drags.take(grabbed(press))),
        when(carried, move || ui::drag_chip(text)),
    )
}

/// The drawing of `bar` on a row of `days`: a bar for days, a line for
/// hours, which says when it starts where the days are `roomy`.
pub(super) fn line(
    planner: Planner,
    bar: ReadSignal<Bar>,
    days: impl Fn() -> Vec<Date> + Copy + 'static,
    roomy: impl Fn() -> bool + 'static,
) -> AnyElement {
    let entry = move || bar.with(|bar| Rc::clone(&bar.entry));
    let look = look(planner, entry);
    let look = move || look.get();
    let banner = untracked(|| entry().banner());
    let text = text(planner, entry, None);
    let grabbed = move |press: &PressEvent, width: Points| {
        let place = bar.with_untracked(|bar| bar.place);
        let share = if width.0 > 0.0 {
            press.position.x.0 / width.0
        } else {
            0.0
        };
        let into = ui::part_at(share, usize::from(place.columns));
        let day = untracked(days)
            .get(usize::from(place.column) + into)
            .copied()
            .unwrap_or_else(|| untracked(entry).first);
        Hold::Event {
            entry: untracked(entry),
            day,
            grab: 0.0,
        }
    };
    if banner {
        let width = stored(Points::ZERO);
        let place = move || bar.with(|bar| bar.place);
        let card = move || {
            if place().columns > 3 {
                CardPlace::Below
            } else {
                CardPlace::Beside
            }
        };
        let drawing = ui::event_bar(text, look, place).on_layout(move |bounds: &Bounds<Points>| {
            width.replace(bounds.size.width);
        });
        let bar = wire(
            planner,
            entry,
            text,
            (element_ref(), card),
            drawing,
            move |press| grabbed(press, width.with(|width| *width)),
        );
        view()
            .flex_1()
            .child(ui::bar_base(place))
            .child(with_menu(planner, entry, bar).flex_1())
            .into_element()
    } else {
        let drawing = ui::event_line(text, look, roomy);
        let line = wire(
            planner,
            entry,
            text,
            (element_ref(), || CardPlace::Beside),
            drawing,
            move |press| grabbed(press, Points::ZERO),
        );
        with_menu(planner, entry, line).flex_1().into_element()
    }
}
