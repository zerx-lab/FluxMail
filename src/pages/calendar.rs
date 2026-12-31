//! The calendar workspace: a small month and the calendars beside a day, a
//! week, a month, a year or an agenda. It stays mounted behind other tabs
//! until its own closes; its keys are bound only while it shows. What it
//! shows and its dialogs outlive it.

mod agenda;
mod cursor;
mod daily;
mod drags;
mod editor;
mod events;
mod files;
mod followup;
mod hours;
mod layout;
mod manage;
mod mobile;
mod model;
mod month;
mod moves;
mod navigator;
mod peek;
mod reminder;
mod scope;
mod search;
mod team;
mod year;

use std::{cell::Cell, rc::Rc, time::Duration};

use fluxmail_proto::{
    AccountId, Calendar, CalendarEventId, CalendarId, CalendarKind, CalendarOccurrence, KeywordHue,
    MessageId, ParticipationStatus,
};
use jiff::civil::Date;
use nsh_base::{ContextMenuElement, ContextMenuEvents, MenuElement, MenuEvent};
use nsh_core::{TouchEvent, TouchPhase, keymap::When as KeyWhen, prelude::*};

use self::{
    drags::Drags,
    editor::Edit,
    manage::EditCalendar,
    model::{Draft, Period, Range, Schedule, When},
    peek::Peeks,
};
use crate::{
    i18n::tr,
    nav::{Nav, Tab, ensure_nav},
    store::{
        CalendarLook, CalendarScope, ColumnLayout, Load, Message, PendingReply, Preferences, Store,
        calendar_addresses, calendar_answer, surface_shown, use_preferences, use_store,
    },
    ui::{self, ButtonSize, Icon, Turn, Variant},
};

/// The header's width under which its period switcher folds into a menu and
/// its New event button into an icon.
const COMPACT_WIDTH: f32 = 840.0;

/// How much of the next period shows as it starts to slide in: a step by a
/// held key never blinks.
const STEP_PRESENCE: f32 = 0.4;

/// A step to another period: forward (1) or back (-1), which way it slides
/// in, and how many there were.
#[derive(Clone, Copy, PartialEq)]
struct Step {
    way: i64,
    turn: Turn,
    count: u64,
}

impl Step {
    /// None yet.
    const STILL: Self = Self {
        way: 0,
        turn: Turn::Sideways,
        count: 0,
    };

    /// The step after this one.
    fn next(self, way: i64, turn: Turn) -> Self {
        Self {
            way,
            turn,
            count: self.count.wrapping_add(1),
        }
    }
}

/// Where the person is in the calendar, and what they are doing there.
#[derive(Clone, Copy)]
pub(crate) struct Planner {
    store: Store,
    preferences: Preferences,
    period: Memo<Period>,
    /// The phone opens on the agenda, independently of the wide layout.
    phone_period: Signal<Period>,
    daily: daily::State,
    browsing: Signal<bool>,
    anchor: Signal<Date>,
    today: Signal<Date>,
    /// The present minute of the day.
    minute: Signal<u16>,
    /// Actual time sampled each minute, shared by previews, holds and mail tasks.
    now: Signal<Option<i64>>,
    calendars: Signal<Rc<Vec<Calendar>>>,
    mailboxes: Memo<CalendarScope>,
    /// The addresses each account is invited by, in the order the engine
    /// looks for the one that answers.
    addresses: Signal<Rc<Vec<(AccountId, String)>>>,
    /// The event the last Undo is about, and which offer that is.
    undoes: Stored<Option<(CalendarEventId, u64)>>,
    /// A new event was asked for before the calendars came.
    awaiting: Stored<Option<Creation>>,
    editor: Signal<Option<Rc<Edit>>>,
    reminder: Signal<Option<Rc<reminder::Reminder>>>,
    meeting_mail: Signal<Option<team::Request>>,
    calendar_editor: Signal<Option<Rc<EditCalendar>>>,
    schedule: Signal<Option<Rc<files::schedule::Session>>>,
    import_notice: Signal<Option<u64>>,
    searching: Signal<bool>,
    /// New events a save refused while a dialog was open: their forms open
    /// as it closes.
    refused: Stored<Vec<Edit>>,
    /// Counts the presses that open an event: only the last one's answer
    /// opens the editor.
    opening: Signal<u64>,
    peeks: Peeks,
    drags: Drags,
    /// How many grids of days have the keyboard among them, which takes the
    /// arrows: while it goes from one to another, both or none.
    in_days: Signal<usize>,
    /// How many menus of the calendar and of the activity bar beside it are
    /// open, which take all keys.
    menus: Signal<usize>,
    /// The press under way went down while one was: it closes that and
    /// makes nothing.
    dismisses: Stored<bool>,
    /// Counts the asks for today: the hours go to the present at each.
    reveal: Signal<u64>,
    /// How far down the hours are, for when they show again.
    scrolled: Stored<Option<Points>>,
    /// The last step through the periods.
    stepped: Signal<Step>,
}

pub(crate) fn provide_planner() -> Planner {
    use_context::<Planner>().unwrap_or_else(|| {
        let preferences = use_preferences();
        let today = signal(model::today());
        let minute = signal(0);
        let phone_period = signal(Period::Agenda);
        let daily = daily::State::new();
        let store = use_store();
        let planner = Planner {
            store,
            preferences,
            period: computed(move || {
                if daily.open.get() {
                    Period::Day
                } else if ui::is_cramped() {
                    phone_period.get()
                } else {
                    preferences.calendar().period
                }
            }),
            phone_period,
            daily,
            browsing: signal(false),
            anchor: signal(today.get_untracked()),
            today,
            minute,
            now: signal(ui::now_seconds()),
            calendars: signal(Rc::new(Vec::new())),
            mailboxes: computed(move || store.calendar_scope()),
            addresses: signal(Rc::new(Vec::new())),
            undoes: stored(None),
            awaiting: stored(None),
            editor: signal(None),
            reminder: signal(None),
            meeting_mail: signal(None),
            calendar_editor: signal(None),
            schedule: signal(None),
            import_notice: signal(None),
            searching: signal(false),
            refused: stored(Vec::new()),
            opening: signal(0),
            peeks: Peeks::new(),
            drags: Drags::new(),
            in_days: signal(0),
            menus: signal(0),
            dismisses: stored(false),
            reveal: signal(0),
            scrolled: stored(None),
            stepped: signal(Step::STILL),
        };
        planner.watch_mailboxes();
        provide_context(planner);
        planner
    })
}

/// Tells `count` whether something counts in it: once at the most, and no
/// more as its owner goes.
fn counted(count: Signal<usize>) -> impl Fn(bool) + Clone + 'static {
    // Not of the owner, whose cleanups find what it owned gone.
    let counts = Rc::new(Cell::new(false));
    let tell = move |next: bool| {
        if counts.replace(next) == next {
            return;
        }
        if let Some(held) = untracked(|| count.try_get()) {
            count.try_set(if next {
                held.saturating_add(1)
            } else {
                held.saturating_sub(1)
            });
        }
    };
    let gone = tell.clone();
    cleanup(move || gone(false));
    tell
}

impl Planner {
    /// `menu` of the calendar, whose keys and wheel rest while it is open.
    fn menu(self, menu: MenuElement) -> MenuElement {
        let tell = counted(self.menus);
        menu.on_open_change(move |event: &MenuEvent| {
            if let MenuEvent::OpenChange(open, _) = event {
                tell(*open);
            }
        })
    }

    /// [`Self::menu`] for a menu at the pointer, the activity bar's too:
    /// those open beside the calendar.
    pub(super) fn context_menu(self, menu: ContextMenuElement) -> ContextMenuElement {
        let tell = counted(self.menus);
        menu.on_open_change(move |event: &ContextMenuEvents| {
            if let ContextMenuEvents::OpenChange(open, _) = event {
                tell(*open);
            }
        })
    }

    /// A dialog of the calendar is open (tracked).
    fn editing(self) -> bool {
        self.reminder.with(Option::is_some) || self.working()
    }

    /// A dialog of the calendar other than a reminder's is open (tracked).
    fn working(self) -> bool {
        self.browsing.get()
            || self.searching.get()
            || self.editor.with(Option::is_some)
            || self.meeting_mail.with(Option::is_some)
            || self.calendar_editor.with(Option::is_some)
            || self.schedule.with(Option::is_some)
    }

    fn find(self) {
        self.put_away();
        self.searching.set(true);
    }

    /// How the calendar shows (tracked).
    fn look(self) -> CalendarLook {
        self.preferences.calendar()
    }

    fn change_look(self, change: impl FnOnce(&mut CalendarLook)) {
        let mut look = untracked(|| self.look());
        change(&mut look);
        self.preferences.set_calendar(look);
    }

    fn set_period(self, period: Period) {
        let period = mobile::period(period);
        if self.daily.open.get_untracked() {
            self.put_away_with_days();
            self.daily.close();
        }
        if self.period.get_untracked() == period {
            self.put_away();
        } else {
            self.put_away_with_days();
            if ui::is_cramped() {
                self.phone_period.set(period);
            } else {
                self.change_look(|look| look.period = period);
            }
        }
    }

    /// To the next period (1) or the previous (-1).
    fn step(self, way: i64) {
        self.slide(way, Turn::Sideways);
    }

    fn slide(self, way: i64, turn: Turn) {
        let period = self.period.get_untracked();
        batch(|| {
            self.put_away_with_days();
            self.anchor
                .update(|anchor| *anchor = period.step(*anchor, way));
            self.stepped.update(|step| *step = step.next(way, turn));
        });
    }

    /// Goes to `date`. Days that did not show come in from the side they
    /// lie on.
    fn go_to(self, date: Date) {
        let from = self.anchor.get_untracked();
        let shows = self.period.get_untracked().holds(from, date);
        batch(|| {
            self.anchor.set(date);
            if shows {
                self.put_away();
            } else {
                self.put_away_with_days();
                let way = if date < from { -1 } else { 1 };
                self.stepped
                    .update(|step| *step = step.next(way, Turn::Sideways));
            }
        });
    }

    /// [`Self::step`] by a wheel or a touchpad, unless an open card or menu
    /// or a drag holds on to what shows.
    fn turn(self, way: i64, turn: Turn) {
        let held = untracked(|| {
            self.peeks.is_open() || self.menus.get() > 0 || self.drags.landing().is_some()
        });
        if !held {
            self.slide(way, turn);
        }
    }

    /// Goes to today, and in the hours to the present.
    fn show_today(self) {
        let today = model::today();
        batch(|| {
            self.today.set(today);
            self.go_to(today);
            self.reveal.update(|count| *count = count.wrapping_add(1));
        });
    }

    fn show(self, period: Period, date: Date) {
        batch(|| {
            self.anchor.set(date);
            self.set_period(period);
        });
    }

    /// Follows the clock.
    fn tick(self) {
        let today = model::today();
        let previous = self.today.get_untracked();
        if previous != today {
            if self.daily.open.get_untracked() && self.anchor.get_untracked() == previous {
                self.anchor.set(today);
            }
            self.today.set(today);
        }
        let minute = ui::minute_of_day().unwrap_or_default();
        if self.minute.get_untracked() != minute {
            self.minute.set(minute);
        }
        // The same date and wall minute can occur twice when clocks go
        // back. A timer or wake at the second one must advance deadlines.
        let next = ui::now_seconds();
        let absolute_minute = |instant: i64| instant.div_euclid(60);
        if next.map(absolute_minute) != self.now.get_untracked().map(absolute_minute) {
            self.now.set(next);
        }
    }

    /// The present, to the minute (tracked).
    fn now(self) -> i64 {
        self.now.get().unwrap_or_default()
    }

    /// Whether an event at `when` is over (tracked).
    fn is_over(self, when: When) -> bool {
        when.instants().is_some_and(|(_, end)| end <= self.now())
    }

    /// The hour a new event takes by itself on `date`.
    fn usual_hour(self, date: Date) -> Option<When> {
        model::usual_hour(
            date,
            self.today.get_untracked(),
            self.minute.get_untracked(),
        )
    }

    /// The first own calendar that shows, else the first.
    fn usual_calendar(self) -> Option<CalendarId> {
        self.calendars.with_untracked(|calendars| {
            let own = || {
                calendars
                    .iter()
                    .filter(|calendar| calendar.kind == CalendarKind::Local)
            };
            own()
                .find(|calendar| calendar.enabled)
                .or_else(|| own().next())
                .map(|calendar| calendar.id)
        })
    }

    /// Whether the person has a choice of calendars for a new event.
    fn has_calendar_choice(self) -> bool {
        self.calendars.with_untracked(|calendars| {
            calendars
                .iter()
                .filter(|calendar| calendar.kind == CalendarKind::Local)
                .count()
                > 1
        })
    }

    /// Opens the small form of a new event at `when`, pointing at `anchor`.
    fn create_at(self, when: When, anchor: ElementRef, keyboard: bool) {
        if untracked(|| self.editing()) {
            return;
        }
        let draft = when
            .days()
            .and_then(|(first, _)| Draft::of(when, self.usual_hour(first)?));
        if let Some(draft) = draft {
            self.open_draft(draft, anchor, keyboard);
        }
    }

    /// The pointer goes down: what this press closes is remembered, and it
    /// holds nothing until what it is on says so.
    fn pressing(self) {
        self.peeks.pressing();
        self.dismisses.replace(self.menus.get_untracked() > 0);
        self.drags.clear();
    }

    /// Whether the press under way closes a card or a menu, and is spent on
    /// that.
    fn spent(self) -> bool {
        self.peeks.closed_by_press() || self.dismisses.with(|closes| *closes)
    }

    /// What a press on free room does: opens the small form of a new event
    /// there, unless it is spent.
    fn press_creates(self, press: &PressEvent, when: When, anchor: ElementRef) {
        let keyboard = press.clicks == 0;
        if keyboard || !self.spent() {
            self.create_at(when, anchor, keyboard);
        }
    }

    /// Whether the new event being made is on `date` (tracked).
    fn drafts(self, date: Date) -> bool {
        self.peeks
            .draft()
            .and_then(|draft| draft.when()?.days())
            .is_some_and(|(first, last)| first <= date && date <= last)
    }

    /// [`Self::drafts`] for a new event of whole days.
    fn drafts_whole(self, date: Date) -> bool {
        self.peeks.draft().is_some_and(|draft| draft.all_day) && self.drafts(date)
    }

    /// The color a new event would have (tracked).
    fn draft_color(self) -> AdaptiveColor {
        match self.peeks.draft_calendar() {
            Some(calendar) => self.color(calendar),
            None => ui::hue_color(KeywordHue::Gray),
        }
    }

    /// The title and color of what a drag holds (tracked): free room is a
    /// new event.
    fn held(self) -> (String, AdaptiveColor) {
        match self.drags.held() {
            Some(entry) => (
                moves::titled(&entry.event.summary),
                self.color(entry.event.calendar),
            ),
            None => (
                nsh_core::t!("calendar.new_event"),
                self.usual_calendar()
                    .map_or_else(|| ui::hue_color(KeywordHue::Gray), |id| self.color(id)),
            ),
        }
    }

    /// The form of a new event, today where today shows, else on the first
    /// day meant by the period shown. It opens once there are calendars to
    /// choose from.
    pub(crate) fn create(self) {
        self.begin(Creation::Blank);
    }

    fn begin(self, creation: Creation) {
        if self
            .calendars
            .with_untracked(|calendars| calendars.is_empty())
        {
            self.awaiting.replace(Some(creation));
            return;
        }
        // Another tab may have been in front since the clock was last read.
        self.tick();
        let today = self.today.get_untracked();
        let (message, title) = match creation {
            Creation::Blank => (None, String::new()),
            Creation::FromMail(id, subject) => {
                self.go_to(today);
                (
                    Some(id),
                    subject
                        .trim()
                        .chars()
                        .filter(|c| !c.is_control())
                        .take(200)
                        .collect(),
                )
            }
        };
        let anchor = self.anchor.get_untracked();
        let date = if self.period.get_untracked().holds(anchor, today) {
            today
        } else {
            anchor
        };
        if let Some(when) = self.usual_hour(date) {
            self.edit(Edit::New {
                when,
                title,
                message,
                calendar: None,
                failed: None,
            });
        }
    }

    /// Opens the form of `edit`, which has every field.
    fn edit(self, edit: Edit) {
        if untracked(|| self.editing()) {
            return;
        }
        batch(|| {
            self.put_away();
            self.opening.update(|count| *count = count.wrapping_add(1));
            self.editor.set(Some(Rc::new(edit)));
        });
    }

    /// Opens the form of `edit`, which a save refused: now, or as the dialog
    /// that is open closes.
    fn reopen(self, edit: Edit) {
        if untracked(|| self.editing()) {
            self.refused.with(|refused| refused.push(edit));
        } else {
            self.edit(edit);
        }
    }

    /// Opens the form of a new event that was refused, once no dialog is
    /// open (tracked).
    fn reopen_refused(self) {
        if self.editing() {
            return;
        }
        if let Some(edit) = self.refused.with(Vec::pop) {
            untracked(|| self.edit(edit));
        }
    }

    /// Reads the whole event of `occurrence`, then edits it.
    fn open(self, occurrence: Rc<CalendarOccurrence>) {
        let store = self.store;
        let current = self.calendar_guard(occurrence.calendar);
        if untracked(|| self.editing()) {
            return;
        }
        let request = self.opening.get_untracked().wrapping_add(1);
        self.opening.set(request);
        store.run_operation(async move {
            let loaded = store.calendar_event(occurrence.event).await;
            if self.opening.try_get() != Some(request) || !current() || untracked(|| self.editing())
            {
                return;
            }
            match loaded {
                Ok(Some(event))
                    if event.uid == occurrence.uid && event.calendar == occurrence.calendar =>
                {
                    self.editor.set(Some(Rc::new(Edit::Event {
                        event: Box::new(event),
                        occurrence,
                    })))
                }
                Ok(_) => store.report(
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

    /// The calendar is in front with nothing over it (tracked).
    fn in_front(self, nav: Nav) -> bool {
        self.reminder.with(Option::is_none)
            && self.store.notifications().open_dialogs() == 0
            && self.uncovered(nav)
    }

    /// The calendar is in front, with none of its own work over it. The
    /// window's dialogs, a reminder's among them, are the caller's to count
    /// (tracked).
    fn uncovered(self, nav: Nav) -> bool {
        (nav.active() == Tab::Calendar
            || (nav.calendar_page_open()
                && !nav.settings_page_open()
                && nav.extension_page().is_none()
                && nav.standalone_page().is_none()))
            && !self.working()
            && self.menus.get() == 0
            && !nav.palette_open()
            && !nav.modal_owns_keyboard()
    }

    /// Takes back the offer to undo a change of `event`, which changed again:
    /// it would undo that too.
    fn withdraw_undo(self, event: CalendarEventId) {
        let offer = self
            .undoes
            .with(|undoes| undoes.take_if(|(of, _)| *of == event));
        if let Some((_, offer)) = offer {
            self.store.notifications().consume_offer(offer);
        }
    }

    /// One week's reply takes priority over the series in the outbox. A
    /// rescheduled week keeps the original recurrence ID, not its new start.
    /// Only delivered answers count for attendance and availability.
    fn pending_reply(self, occurrence: &CalendarOccurrence) -> Option<PendingReply> {
        let message = occurrence.message?;
        let account = self.calendar(occurrence.calendar)?.account?;
        self.store
            .with_invitation_replies(account, message, |items| {
                items
                    .iter()
                    .filter(|item| {
                        item.reply.uid == occurrence.uid
                            && item.reply.recurrence_id.as_ref().is_none_or(|id| {
                                if id.all_day {
                                    id.seconds == occurrence.instance
                                } else {
                                    editor::instant(id) == Some(occurrence.instance)
                                }
                            })
                    })
                    .max_by_key(|item| item.reply.recurrence_id.is_some())
                    .cloned()
            })
    }

    /// How the person answered the invitation `occurrence` is from
    /// (tracked); `None` where nobody asked them.
    fn answer(self, occurrence: &CalendarOccurrence) -> Option<ParticipationStatus> {
        self.calendars.with(|calendars| {
            self.addresses
                .with(|addresses| calendar_answer(occurrence, calendars, addresses))
        })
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

enum Creation {
    Blank,
    FromMail(MessageId, String),
}

/// Offered only in a shell that hosts the calendar. No mail body, addresses
/// or recipients are copied into the new local event.
pub(super) fn from_mail() -> Option<impl Fn(MessageId, String) + Copy + 'static> {
    let planner = use_context::<Planner>()?;
    let nav = ensure_nav();
    Some(move |id, subject| {
        nav.show_calendar(move || planner.begin(Creation::FromMail(id, subject)))
    })
}

/// Shows the calendar, then runs `then` if navigation was accepted.
pub(crate) fn open_calendar(nav: Nav, then: impl FnOnce(Planner) + 'static) {
    let planner = provide_planner();
    nav.show_calendar(move || then(planner));
}

/// The dialogs of the calendar, held by the workbench so another tab coming
/// to the front never drops a draft.
pub(crate) fn calendar_dialogs() -> [AnyElement; 7] {
    let planner = provide_planner();
    effect(move || planner.reopen_refused());
    [
        reminder::overlay(planner).into_element(),
        team::overlay(planner).into_element(),
        editor::overlay(planner).into_element(),
        manage::overlay(planner).into_element(),
        files::schedule::overlay(planner).into_element(),
        when(
            move || planner.searching.get(),
            move || search::dialog(planner),
        )
        .into_element(),
        when(
            move || {
                planner.browsing.get()
                    && planner.calendar_editor.with(Option::is_none)
                    && planner.schedule.with(Option::is_none)
            },
            move || mobile::browse(planner),
        )
        .into_element(),
    ]
}

pub(crate) fn calendar_surface() -> impl IntoElement {
    let planner = provide_planner();
    let store = planner.store;
    let ready = move || matches!(store.load(), Load::Ready);
    planner.tick();
    set_interval(Duration::from_secs(30), move || planner.tick());
    effect(move || {
        let _awake = (lifecycle(), wake_count(), ui::local_zone());
        untracked(|| planner.tick());
    });
    // A card and a drag belong to what is on screen, which goes with the
    // tab, be it closed or behind another.
    let shown = surface_shown();
    effect(move || {
        if !shown() {
            untracked(|| planner.put_away_with_days());
            planner.drags.clear();
            planner.awaiting.replace(None);
        }
    });
    cleanup(move || {
        peek::leave(planner);
        let _ = planner.awaiting.try_with(|awaiting| *awaiting = None);
    });

    let calendars_shown = signal(None);
    let calendars = resource(
        move || ready().then(|| store.calendar_revision()),
        move |revision, _| async move { store.calendars().await.map(|rows| (revision, rows)) },
    );
    effect(move || {
        if let Some((revision, calendars)) = calendars.get()
            && revision == store.calendar_revision()
        {
            planner.show_calendars(calendars);
            calendars_shown.set(Some(revision));
            if let Some(creation) = planner.awaiting.replace(None) {
                untracked(|| planner.begin(creation));
            }
        }
    });
    // An invitation may be to any address the account sends from.
    let identities = resource(
        move || ready().then(|| store.calendar_revision()),
        move |_, _| {
            let read = planner.mailboxes.get_untracked();
            async move { store.identities().await.map(|rows| (read, rows)) }
        },
    );
    effect(move || {
        let addresses = calendar_addresses(
            store.accounts(),
            identities
                .get()
                .map(|(read, mut rows)| {
                    let now = planner.mailboxes.get();
                    rows.retain(|row| read.unchanged(&now, Some(row.account)));
                    rows
                })
                .unwrap_or_default(),
        );
        if planner.addresses.with_untracked(|held| **held != addresses) {
            planner.addresses.set(Rc::new(addresses));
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
        move |(range, zone, revision), _| async move {
            let occurrences = match range.instants() {
                Some((from, to)) => store.calendar_events(from, to, zone).await?,
                None => Vec::new(),
            };
            Ok::<_, Message>((revision, Rc::new(Schedule::new(range, occurrences))))
        },
    );
    // The last answer shows while the next one is on its way, as long as it
    // has the days that show. Events wait for their calendars, which say
    // their color and whether they can change. In particular, never show
    // an empty agenda for a hidden calendar while its switch still says
    // "on": a second press would then hide it again.
    let latest = signal(None);
    effect(move || {
        if let Some((revision, schedule)) = events.get()
            && calendars_shown.get() == Some(revision)
            && revision == store.calendar_revision()
        {
            latest.set(Some((planner.mailboxes.get_untracked(), Shown(schedule))));
        }
    });
    let current = computed(move || {
        let (read, loaded) = latest.get()?;
        Some(planner.visible_days(&read, &loaded))
    });
    let schedule = computed(move || {
        let shown = Range::shown(planner.period.get(), planner.anchor.get());
        current
            .get()
            .filter(|schedule| schedule.0.range.covers(shown))
            .filter(|_| planner.calendars.with(|calendars| !calendars.is_empty()))
    });
    // A dropped event shows at its new place now, or the calendar could not
    // load it.
    effect(move || {
        if schedule.with(Option::is_some) || events.error().is_some() {
            untracked(|| planner.drags.settle());
        }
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
            let plan = planner.daily.open.get();
            untracked(move || {
                ui::cross_fade(match period {
                    Period::Day if plan => daily::plan(planner, schedule).into_element(),
                    Period::Day | Period::Week => {
                        hours::hours(planner, schedule, period).into_element()
                    }
                    Period::Month => month::month(planner, schedule).into_element(),
                    Period::Year => year::year(planner, schedule).into_element(),
                    Period::Agenda => agenda::agenda(planner, schedule).into_element(),
                })
                .flex_1()
                .min_h(px(0.0))
            })
        }));
    let compact = untracked(ui::is_cramped);
    let main = view()
        .flex_1()
        .min_h(px(0.0))
        .on_touch(move |touch: &TouchEvent| {
            if touch.phase == TouchPhase::Start {
                planner.pressing();
            }
        })
        .child(if compact {
            mobile::toolbar(planner).into_element()
        } else {
            toolbar(planner).into_element()
        })
        .child(
            stepping(planner.stepped, body)
                .flex_1()
                .min_h(px(0.0))
                .overflow_hidden(),
        )
        .child(peek::overlay(planner, schedule));
    if compact {
        main.into_element()
    } else {
        let nav = ensure_nav();
        ui::nav_columns(
            ColumnLayout::current(),
            move || nav.sidebar_open(),
            move || manage::sidebar(planner).into_element(),
            main,
        )
    }
}

/// `body` sliding in a little from where a step came from: a side, or for
/// a wheel turned down below. The keyboard can step faster than a slide
/// lasts: each starts over from its side.
fn stepping(stepped: Signal<Step>, body: View) -> View {
    let across = animated_value(0.0);
    let down = animated_value(0.0);
    let presence = animated_value(1.0);
    let seen = stored(stepped.get_untracked().count);
    effect(move || {
        let step = stepped.get();
        if seen.replace(step.count) == step.count || reduce_motion() {
            return;
        }
        let from = if step.way < 0 {
            -ui::SLIDE_LG
        } else {
            ui::SLIDE_LG
        };
        let (shift, still) = match step.turn {
            Turn::Sideways => (across, down),
            Turn::Down => (down, across),
        };
        still.set(0.0);
        shift.set(from);
        presence.set(STEP_PRESENCE);
        let _ = shift.timing(0.0, ui::BASE_MS, Easing::EaseOut);
        let _ = presence.timing(1.0, ui::BASE_MS, Easing::EaseOut);
    });
    view().child(
        body.bind_translate_x(&across)
            .bind_translate_y(&down)
            .bind_opacity(&presence),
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

/// The periods, what each is called and the key that shows it.
const PERIODS: [(Period, &str, &str); 5] = [
    (Period::Day, "calendar.period.day", "d"),
    (Period::Week, "calendar.period.week", "w"),
    (Period::Month, "calendar.period.month", "m"),
    (Period::Year, "calendar.period.year", "y"),
    (Period::Agenda, "calendar.period.agenda", "a"),
];

fn toolbar(planner: Planner) -> impl IntoElement {
    let width = signal(Points::ZERO);
    let compact = computed(move || {
        let width = width.get().0;
        // Not laid out yet: the window's, without the columns beside it.
        let width = if width > 0.0 {
            width
        } else {
            window().width.0 - 300.0
        };
        width < COMPACT_WIDTH
    });
    let compact = move || compact.get();
    let numbered = move || planner.look().week_numbers && planner.period.get() == Period::Week;
    ui::calendar_toolbar(
        move || planner.period.get().title(planner.anchor.get()),
        when(numbered, move || {
            ui::week_badge(move || {
                nsh_core::t!(
                    "calendar.week_number",
                    number = model::week_number(model::week_start(planner.anchor.get()))
                )
            })
        }),
        view()
            .flex_row()
            .items_center()
            .gap_2()
            .child(
                view()
                    .flex_row()
                    .items_center()
                    .gap_0p5()
                    .child(
                        ui::keyed_icon_button(
                            Icon::ChevronLeft,
                            "calendar.period.previous",
                            "left",
                        )
                        .on_press(move || planner.step(-1)),
                    )
                    .child(
                        ui::keyed_button("calendar.today", "t")
                            .on_press(move || planner.show_today()),
                    )
                    .child(
                        ui::keyed_icon_button(Icon::ChevronRight, "calendar.period.next", "right")
                            .on_press(move || planner.step(1)),
                    ),
            )
            .child(
                when(compact, move || period_menu(planner)).otherwise(move || {
                    ui::period_switcher(
                        "calendar.period",
                        PERIODS,
                        move || planner.period.get(),
                        move |period| planner.set_period(period),
                    )
                }),
            )
            .child(
                ui::keyed_icon_button(Icon::Search, "calendar.find", "mod+f")
                    .on_press(move || planner.find()),
            )
            .child(look_menu(planner))
            .child(
                when(compact, move || {
                    ui::sized_primary_icon_button(
                        ButtonSize::Sm,
                        Icon::Plus,
                        tr("calendar.new_event"),
                    )
                    .on_press(move || planner.create())
                })
                .otherwise(move || {
                    ui::sized_icon_label_button(
                        Variant::Primary,
                        ButtonSize::Sm,
                        Icon::Plus,
                        tr("calendar.new_event"),
                    )
                    .on_press(move || planner.create())
                }),
            ),
        move |next| {
            if width.get_untracked() != next {
                width.set(next);
            }
        },
    )
}

/// The periods as a menu, where the header has no room for all of them.
fn period_menu(planner: Planner) -> impl IntoElement {
    let current = move || {
        let period = planner.period.get();
        PERIODS
            .iter()
            .find(|(offered, ..)| *offered == period)
            .map(|(_, name, _)| nsh_core::t!(*name))
            .unwrap_or_default()
    };
    planner
        .menu(ui::trailing_menu(ui::menu_button(
            ButtonSize::Sm,
            current,
            move || {
                nsh_core::t!(
                    "calendar.field_value",
                    field = nsh_core::t!("calendar.period"),
                    value = current()
                )
            },
        )))
        .children(
            PERIODS
                .into_iter()
                .filter(|(period, _, _)| mobile::period(*period) == *period)
                .map(move |(period, name, _)| {
                    ui::check_menu_item(
                        tr(name),
                        move || planner.period.get() == period,
                        move || planner.set_period(period),
                    )
                }),
        )
}

/// What the days show beside their events.
fn look_menu(planner: Planner) -> impl IntoElement {
    planner
        .menu(ui::trailing_menu(ui::menu_trigger(
            ButtonSize::Sm,
            Icon::SlidersHorizontal,
            tr("calendar.view_options"),
        )))
        .child(ui::toggle_menu_item(
            tr("calendar.show_weekends"),
            move || planner.look().weekends,
            move || planner.change_look(|look| look.weekends = !look.weekends),
        ))
        .child(ui::toggle_menu_item(
            tr("calendar.show_week_numbers"),
            move || planner.look().week_numbers,
            move || planner.change_look(|look| look.week_numbers = !look.week_numbers),
        ))
}

/// The page's keys, bound only while it is in front with nothing over it: a
/// bound key is taken even where its handler does nothing.
fn bind_keys(planner: Planner) {
    let nav = ensure_nav();
    // A new event in its small form is typed in, also where the focus is on
    // one of its switches.
    let free = computed(move || planner.in_front(nav) && planner.peeks.draft().is_none());
    let once = KeyOptions {
        when: KeyWhen::NotEditing,
        ..Default::default()
    };
    // Among the days of a grid the arrows are the keyboard's own.
    effect(move || {
        if !free.get() || planner.in_days.get() > 0 {
            return;
        }
        let held = KeyOptions {
            repeat: true,
            ..once
        };
        on_key_with("left", held, move |_| planner.step(-1));
        on_key_with("right", held, move |_| planner.step(1));
    });
    effect(move || {
        if !free.get() {
            return;
        }
        on_key_with("t", once, move |_| planner.show_today());
        on_key_with("p", once, move |_| daily::toggle(planner));
        on_key_with("n", once, move |_| planner.create());
        on_key_with("mod+f", once, move |_| planner.find());
        for (period, _, key) in PERIODS {
            if mobile::period(period) != period {
                continue;
            }
            on_key_with(key, once, move |_| planner.set_period(period));
        }
    });
}
