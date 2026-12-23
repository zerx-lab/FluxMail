//! The calendar workspace: the calendars beside a day, a week, a month, a
//! year or an agenda. What it shows and its dialogs outlive tab changes;
//! queries and keys live only while the tab shows.

mod editor;
mod manage;
mod model;
mod views;

use std::{rc::Rc, time::Duration};

use fluxmail_proto::{Calendar, CalendarId, CalendarOccurrence, KeywordHue};
use jiff::civil::Date;
use nsh_core::{keymap::When, prelude::*};

use self::{
    editor::Edit,
    manage::EditCalendar,
    model::{Period, Range, Schedule},
};
use crate::{
    i18n::tr,
    nav::{Tab, ensure_nav},
    store::{Load, Message, Store, use_store},
    ui::{self, ButtonSize, Icon, Variant},
};

/// Where the person is in the calendar, and what they are editing.
#[derive(Clone, Copy)]
pub(crate) struct Planner {
    period: Signal<Period>,
    anchor: Signal<Date>,
    today: Signal<Date>,
    /// The present minute of the day.
    minute: Signal<u16>,
    calendars: Signal<Rc<Vec<Calendar>>>,
    editor: Signal<Option<Rc<Edit>>>,
    calendar_editor: Signal<Option<Rc<EditCalendar>>>,
    /// Counts the presses that open an event: only the last one's answer
    /// opens the editor.
    opening: Signal<u64>,
}

pub(crate) fn provide_planner() -> Planner {
    use_context::<Planner>().unwrap_or_else(|| {
        let today = model::today();
        let planner = Planner {
            period: signal(Period::Month),
            anchor: signal(today),
            today: signal(today),
            minute: signal(0),
            calendars: signal(Rc::new(Vec::new())),
            editor: signal(None),
            calendar_editor: signal(None),
            opening: signal(0),
        };
        provide_context(planner);
        planner
    })
}

impl Planner {
    /// A dialog of the calendar is open (tracked).
    fn editing(self) -> bool {
        self.editor.with(Option::is_some) || self.calendar_editor.with(Option::is_some)
    }

    fn step(self, steps: i64) {
        let period = self.period.get_untracked();
        self.anchor
            .update(|anchor| *anchor = period.step(*anchor, steps));
    }

    fn show_today(self) {
        let today = model::today();
        batch(|| {
            self.today.set(today);
            self.anchor.set(today);
        });
    }

    fn show(self, period: Period, date: Date) {
        batch(|| {
            self.anchor.set(date);
            self.period.set(period);
        });
    }

    /// Follows the clock.
    fn tick(self) {
        let today = model::today();
        if self.today.get_untracked() != today {
            self.today.set(today);
        }
        let minute = ui::minute_of_day().unwrap_or_default();
        if self.minute.get_untracked() != minute {
            self.minute.set(minute);
        }
    }

    /// A new event from 09:00 to 10:00 on `date`.
    fn create_on(self, date: Date) {
        self.create_at(date, 9 * 60);
    }

    /// A new event of an hour from `minute` of `date`.
    fn create_at(self, date: Date, minute: u16) {
        if untracked(|| self.editing()) {
            return;
        }
        let Some(start) = model::at_minute(date, minute) else {
            return;
        };
        let end = start.saturating_add(3600);
        self.opening.update(|count| *count = count.wrapping_add(1));
        self.editor.set(Some(Rc::new(Edit::New { start, end })));
    }

    /// A new event today where today shows, else on the first day meant by
    /// the period shown.
    fn create(self) {
        let today = model::today();
        let anchor = self.anchor.get_untracked();
        let shown = match self.period.get_untracked() {
            Period::Month => today.first_of_month() == anchor.first_of_month(),
            period => {
                let (first, days) = period.days(anchor);
                first <= today && today < model::add_days(first, days)
            }
        };
        self.create_on(if shown { today } else { anchor });
    }

    /// Reads the whole event of `occurrence`, then edits it.
    fn open(self, store: Store, occurrence: Rc<CalendarOccurrence>) {
        if untracked(|| self.editing()) {
            return;
        }
        let request = self.opening.get_untracked().wrapping_add(1);
        self.opening.set(request);
        store.run_operation(async move {
            let loaded = store.calendar_event(occurrence.event).await;
            if self.opening.try_get() != Some(request) || untracked(|| self.editing()) {
                return;
            }
            match loaded {
                Ok(Some(event)) => self.editor.set(Some(Rc::new(Edit::Event {
                    event: Box::new(event),
                    occurrence,
                }))),
                Ok(None) => store.report(
                    "calendar.open_failed",
                    Message::Label("calendar.event_gone"),
                ),
                Err(error) => store.report("calendar.open_failed", error),
            }
        });
    }

    fn calendar(self, id: CalendarId) -> Option<Calendar> {
        self.calendars
            .with(|calendars| calendars.iter().find(|calendar| calendar.id == id).cloned())
    }

    /// The color of a calendar's events (tracked).
    fn color(self, id: CalendarId) -> AdaptiveColor {
        ui::hue_color(self.calendars.with(|calendars| {
            calendars
                .iter()
                .find(|calendar| calendar.id == id)
                .map_or(KeywordHue::Gray, |calendar| calendar.color)
        }))
    }
}

/// The dialogs of the calendar, held by the workbench so another tab coming
/// to the front never drops a draft.
pub(crate) fn calendar_dialogs() -> [AnyElement; 2] {
    let planner = provide_planner();
    [
        editor::overlay(planner).into_element(),
        manage::overlay(planner).into_element(),
    ]
}

pub(crate) fn calendar_surface() -> impl IntoElement {
    let store = use_store();
    let planner = provide_planner();
    let ready = move || matches!(store.load(), Load::Ready);
    planner.tick();
    set_interval(Duration::from_secs(30), move || planner.tick());

    let calendars = resource(
        move || ready().then(|| store.calendar_revision()),
        move |_, _| async move { store.calendars().await },
    );
    effect(move || {
        if let Some(calendars) = calendars.get() {
            planner.calendars.set(Rc::new(calendars));
        }
    });

    let range = computed(move || Range::around(planner.period.get(), planner.anchor.get()));
    let events = resource(
        move || {
            ready().then(|| {
                let zone = ui::local_zone().iana_name().map(str::to_owned);
                (range.get(), zone, store.calendar_revision())
            })
        },
        move |(range, zone, _), _| async move {
            let occurrences = match range.instants() {
                Some((from, to)) => store.calendar_events(from, to, zone).await?,
                None => Vec::new(),
            };
            Ok::<_, Message>(Rc::new(Schedule::new(range, occurrences)))
        },
    );
    // An answer for a period left behind never shows as this one's, but one
    // that holds all of this one's days shows until its own comes.
    let schedule = computed(move || {
        events
            .get()
            .filter(|schedule| schedule.range.covers(range.get()))
            .map(Shown)
    });
    bind_keys(planner);

    let body = view()
        .flex_1()
        .min_h(px(0.0))
        .child(when(
            move || events.error().is_some() || calendars.error().is_some(),
            move || {
                ui::retry_state("calendar.load_failed", move || {
                    calendars.refetch();
                    events.refetch();
                })
            },
        ))
        .child(dynamic(move || {
            let period = planner.period.get();
            untracked(move || {
                ui::cross_fade(match period {
                    Period::Day | Period::Week => {
                        views::hours(store, planner, schedule, period).into_element()
                    }
                    Period::Month => views::month(store, planner, schedule).into_element(),
                    Period::Year => views::year(planner, schedule).into_element(),
                    Period::Agenda => views::agenda(store, planner, schedule).into_element(),
                })
                .flex_1()
                .min_h(px(0.0))
            })
        }));
    ui::nav_columns(
        manage::sidebar(store, planner),
        view()
            .flex_1()
            .min_h(px(0.0))
            .child(ui::calendar_toolbar(
                move || planner.period.get().title(planner.anchor.get()),
                controls(planner),
            ))
            .child(body),
    )
}

/// The loaded schedule, compared by identity: each load makes a new one.
#[derive(Clone)]
struct Shown(Rc<Schedule>);

impl PartialEq for Shown {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

fn controls(planner: Planner) -> impl IntoElement {
    view()
        .flex_row()
        .items_center()
        .gap_2()
        .child(
            ui::sized_button(Variant::Outline, ButtonSize::Sm, tr("calendar.today"))
                .on_press(move || planner.show_today()),
        )
        .child(
            view()
                .flex_row()
                .items_center()
                .child(
                    ui::header_button(Icon::ChevronLeft, "calendar.period.previous", || false)
                        .on_press(move || planner.step(-1)),
                )
                .child(
                    ui::header_button(Icon::ChevronRight, "calendar.period.next", || false)
                        .on_press(move || planner.step(1)),
                ),
        )
        .child(ui::period_switcher(
            "calendar.period",
            [
                (Period::Day, "calendar.period.day"),
                (Period::Week, "calendar.period.week"),
                (Period::Month, "calendar.period.month"),
                (Period::Year, "calendar.period.year"),
                (Period::Agenda, "calendar.period.agenda"),
            ],
            move || planner.period.get(),
            move |period| planner.period.set(period),
        ))
        .child(
            ui::sized_icon_label_button(
                Variant::Primary,
                ButtonSize::Sm,
                Icon::Plus,
                tr("calendar.new_event"),
            )
            .on_press(move || planner.create()),
        )
}

/// The page's keys, bound only while it is in front with nothing over it: a
/// bound key is taken even where its handler does nothing.
fn bind_keys(planner: Planner) {
    let nav = ensure_nav();
    let free = computed(move || {
        nav.active() == Tab::Calendar
            && !planner.editing()
            && !nav.palette_open()
            && !nav.modal_owns_keyboard()
    });
    effect(move || {
        if !free.get() {
            return;
        }
        let once = KeyOptions {
            when: When::NotEditing,
            ..Default::default()
        };
        let held = KeyOptions {
            repeat: true,
            ..once
        };
        on_key_with("left", held, move |_| planner.step(-1));
        on_key_with("right", held, move |_| planner.step(1));
        on_key_with("t", once, move |_| planner.show_today());
        on_key_with("n", once, move |_| planner.create());
        for (key, period) in [
            ("d", Period::Day),
            ("w", Period::Week),
            ("m", Period::Month),
            ("y", Period::Year),
            ("a", Period::Agenda),
        ] {
            on_key_with(key, once, move |_| planner.period.set(period));
        }
    });
}
