//! What opens at an event or a day without leaving the calendar: an event's
//! card, the list of a day's events, and the small form of a new event.

mod zone;

use std::{collections::HashSet, rc::Rc};

use fluxmail_proto::{CalendarId, CalendarOccurrence, InvitationResponse, Participant};
use jiff::civil::Date;
use nsh_core::{element::ElementTarget, keymap::When as WhenKeys, prelude::*};

use super::{
    Planner, Shown,
    editor::{self, Edit, Scope},
    events,
    model::{self, Draft, Entry, Key, Period, When},
    moves,
};
use crate::{
    i18n::tr,
    mail_security::{LinkDecision, inspect_link},
    nav::ensure_nav,
    store::{Message, Store},
    ui::{self, ButtonSize, CardPlace, CardStage, Icon, Variant},
};

/// What a card is about.
#[derive(Clone)]
pub(super) enum Peek {
    Event(Rc<Entry>),
    /// All events of a day.
    Day(Date),
    /// A new event, as [`Peeks::draft`] has it.
    New,
}

/// A card that is open, or was: what it is about and where.
struct Opened {
    peek: Peek,
    anchor: ElementRef,
    place: CardPlace,
    /// The keyboard opened it: it goes into the card, and back as it closes.
    keyboard: bool,
}

/// Compared by identity: each opening is its own.
#[derive(Clone)]
struct Card(Rc<Opened>);

impl PartialEq for Card {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

/// The calendar's cards: one at a time.
#[derive(Clone, Copy)]
pub(super) struct Peeks {
    open: Signal<Option<Card>>,
    /// The last one that opened, which still shows while it goes.
    last: Signal<Option<Card>>,
    /// The one that was open as the pointer went down: the press outside it
    /// closes it, and may do nothing more.
    pressed: Stored<Option<Card>>,
    /// The new event being made.
    draft: Signal<Option<Draft>>,
    /// The same, kept while its small form goes: the form still shows it,
    /// and still points at its block in the hours.
    kept: Signal<Option<Draft>>,
    /// What the last card points at went before the card did, which has no
    /// place any more.
    lost: Signal<bool>,
    title: Signal<String>,
    calendar: Signal<Option<fluxmail_proto::CalendarId>>,
}

impl Peeks {
    pub(super) fn new() -> Self {
        Self {
            open: signal(None),
            last: signal(None),
            pressed: stored(None),
            draft: signal(None),
            kept: signal(None),
            lost: signal(false),
            title: signal(String::new()),
            calendar: signal(None),
        }
    }

    pub(super) fn retire(self, removed: &HashSet<CalendarId>) {
        let affected = |card: &Card| matches!(&card.0.peek, Peek::Event(entry) if removed.contains(&entry.event.calendar));
        self.pressed.with(|card| {
            if card.as_ref().is_some_and(affected) {
                *card = None;
            }
        });
        if self
            .last
            .with_untracked(|card| card.as_ref().is_some_and(affected))
        {
            self.lost.set(true);
            self.open.set(None);
            self.last.set(None);
        }
    }

    fn show(self, opened: Opened) {
        let card = Card(Rc::new(opened));
        batch(|| {
            self.lost.set(false);
            self.last.set(Some(card.clone()));
            self.open.set(Some(card));
        });
    }

    fn open(self, peek: Peek, anchor: ElementRef, place: CardPlace, keyboard: bool) {
        batch(|| {
            self.draft.set(None);
            self.kept.set(None);
            self.show(Opened {
                peek,
                anchor,
                place,
                keyboard,
            });
        });
    }

    fn create(self, draft: Draft, anchor: ElementRef, place: CardPlace, keyboard: bool) {
        batch(|| {
            self.title.set(String::new());
            self.revise(draft);
            self.show(Opened {
                peek: Peek::New,
                anchor,
                place,
                keyboard,
            });
        });
    }

    /// The new event being made is `draft` now.
    fn revise(self, draft: Draft) {
        batch(|| {
            self.draft.set(Some(draft));
            self.kept.set(Some(draft));
        });
    }

    /// The card is gone, its exit over.
    fn gone(self) {
        if !untracked(|| self.is_open()) {
            self.kept.set(None);
        }
    }

    /// How the card shows (tracked).
    fn stage(self) -> CardStage {
        if self.is_open() {
            CardStage::Open
        } else if self.lost.get() {
            CardStage::Lost
        } else {
            CardStage::Leaving
        }
    }

    /// Closes what is open and drops a new event with it, which
    /// [`Planner::put_away`] keeps.
    fn close(self) {
        batch(|| {
            self.draft.set(None);
            self.open.set(None);
        });
    }

    /// Closes it from the keyboard's side: the focus goes back to where it
    /// was before the card.
    fn close_back(self) {
        let back = self
            .open
            .with_untracked(|card| card.as_ref().filter(|card| card.0.keyboard).cloned());
        self.close();
        if let Some(card) = back {
            card.0.anchor.focus();
        }
    }

    /// The new event being made (tracked).
    pub(super) fn draft(self) -> Option<Draft> {
        self.draft.get()
    }

    /// [`Self::draft`], or the last one while its small form goes (tracked).
    pub(super) fn drawn_draft(self) -> Option<Draft> {
        self.kept.get()
    }

    /// What the new event is called so far (tracked).
    pub(super) fn draft_title(self) -> String {
        self.title.with(|title| moves::titled(title))
    }

    /// The calendar the new event goes to (tracked).
    pub(super) fn draft_calendar(self) -> Option<fluxmail_proto::CalendarId> {
        self.calendar.get()
    }

    pub(super) fn is_open(self) -> bool {
        self.open.with(Option::is_some)
    }

    /// Whether the card of the event `key` is open (tracked).
    pub(super) fn shows(self, key: Key) -> bool {
        self.open
            .with(|card| card.as_ref().is_some_and(|card| card.is_of(key)))
    }

    /// Whether the list of `date` is open (tracked).
    pub(super) fn lists(self, date: Date) -> bool {
        self.open.with(|card| {
            matches!(card, Some(card) if matches!(card.0.peek, Peek::Day(day) if day == date))
        })
    }

    /// The pointer went down: what it closes by it is remembered.
    pub(super) fn pressing(self) {
        let open = self.open.get_untracked();
        self.pressed.replace(open);
    }

    /// Whether the press under way closed a card, for a press on free room,
    /// which then does nothing else.
    pub(super) fn closed_by_press(self) -> bool {
        self.pressed.with(|card| card.is_some())
    }

    /// Whether the press under way closed the card of the event `key`: a
    /// press on an event closes its own card again.
    pub(super) fn toggled(self, key: Key) -> bool {
        self.pressed
            .with(|card| card.as_ref().is_some_and(|card| card.is_of(key)))
    }

    /// Whether the press under way closed the list of `date`, as
    /// [`Self::toggled`].
    pub(super) fn listed(self, date: Date) -> bool {
        self.pressed.with(|card| {
            matches!(card, Some(card) if matches!(card.0.peek, Peek::Day(day) if day == date))
        })
    }

    /// Closes what is open as the calendar goes with its tab.
    pub(super) fn drop_open(self) {
        self.draft.try_set(None);
        self.open.try_set(None);
    }

    /// Closes the card at `anchor`, which goes, or cuts its exit short.
    pub(super) fn forget(self, anchor: ElementRef) {
        let here = self
            .last
            .try_get()
            .flatten()
            .is_some_and(|card| card.0.anchor == anchor);
        if here {
            self.lost.try_set(true);
            self.drop_open();
        }
    }
}

impl Planner {
    /// Closes the card or the small form that is open. A new event with a
    /// title is kept: only Escape drops one.
    pub(super) fn put_away(self) {
        save_draft(self);
        self.peeks.close();
    }

    /// [`Self::put_away`] as the days that show go, and what the card points
    /// at with them: it goes at once.
    pub(super) fn put_away_with_days(self) {
        batch(|| {
            self.put_away();
            self.peeks.lost.set(true);
        });
    }

    /// Opens the card of `peek` at `anchor` in place of what is open.
    pub(super) fn open_card(
        self,
        peek: Peek,
        anchor: ElementRef,
        place: CardPlace,
        keyboard: bool,
    ) {
        save_draft(self);
        self.peeks.open(peek, anchor, place, keyboard);
    }

    /// Opens the small form of a new event at `draft`, pointing at `anchor`,
    /// in place of what is open.
    pub(super) fn open_draft(self, draft: Draft, anchor: ElementRef, keyboard: bool) {
        save_draft(self);
        // A day alone is as wide as the calendar: no room beside it.
        let place = if self.period.get_untracked() == Period::Day {
            CardPlace::Below
        } else {
            CardPlace::Beside
        };
        self.peeks.create(draft, anchor, place, keyboard);
    }
}

impl Card {
    fn is_of(&self, key: Key) -> bool {
        matches!(&self.0.peek, Peek::Event(entry) if entry.key() == key)
    }
}

/// The card that is open, if one is.
pub(super) fn overlay(planner: Planner, schedule: Memo<Option<Shown>>) -> impl IntoElement {
    let peeks = planner.peeks;
    // Where the keyboard goes as a card opens by it.
    let first = element_ref();
    ui::card_popover(
        move || peeks.stage(),
        move || {
            peeks.last.with(|card| {
                card.as_ref()
                    .and_then(|card| Option::<ElementTarget>::from(card.0.anchor))
            })
        },
        move || {
            peeks
                .last
                .with(|card| card.as_ref().map_or(CardPlace::Beside, |card| card.0.place))
        },
        move |outside| {
            if outside {
                planner.put_away();
            } else {
                peeks.close_back();
            }
        },
        move || {
            let by_keyboard = peeks
                .open
                .with_untracked(|card| card.as_ref().is_some_and(|card| card.0.keyboard));
            if by_keyboard {
                first.focus();
            }
        },
        move || peeks.gone(),
        dynamic(move || {
            let card = peeks.last.get()?;
            Some(untracked(|| match &card.0.peek {
                Peek::Event(entry) => {
                    event_card(planner, schedule, entry, (first, card.0.keyboard)).into_element()
                }
                Peek::Day(date) => {
                    day_card(planner, schedule, *date, card.0.anchor, first).into_element()
                }
                Peek::New => quick_form(planner).into_element(),
            }))
        }),
    )
}

/// The calendar goes with its tab, and its card with it: a new event with a
/// title is kept.
pub(super) fn leave(planner: Planner) {
    save_draft(planner);
    planner.peeks.drop_open();
}

/// Saves the new event of the small form, if it has a title. The form does
/// not wait for it: where it fails the one with every field has what was
/// typed and says why.
fn save_draft(planner: Planner) {
    let (store, peeks) = (planner.store, planner.peeks);
    let title = peeks.title.get_untracked();
    let Some(when) = peeks.draft.get_untracked().and_then(Draft::when) else {
        return;
    };
    if title.trim().is_empty() {
        return;
    }
    let calendar = peeks.calendar.get_untracked();
    store.run_operation(async move {
        let saved = match editor::new_event(title.clone(), calendar, when) {
            Ok(draft) => store.save_calendar_event(draft).await,
            Err(key) => Err(Message::Label(key)),
        };
        if let Err(error) = saved {
            planner.reopen(Edit::New {
                when,
                title,
                message: None,
                calendar,
                failed: Some(error),
            });
        }
    });
}

fn quick_form(planner: Planner) -> impl IntoElement {
    let peeks = planner.peeks;
    peeks.calendar.set(planner.usual_calendar());
    let draft = move || peeks.drawn_draft();
    let whole = move || draft().is_some_and(|draft| draft.all_day);
    let edit = move |change: fn(Draft, u16) -> Draft, minute: u16| {
        if let Some(draft) = peeks.draft.get_untracked() {
            peeks.revise(change(draft, minute));
        }
    };
    let blank = move || peeks.title.with(|title| title.trim().is_empty());
    let save = move || {
        if !untracked(blank) {
            save_draft(planner);
            peeks.close_back();
        }
    };
    let interval = computed(move || {
        peeks
            .draft
            .get()
            .and_then(Draft::when)
            .and_then(When::instants)
    });
    let conflicts = editor::conflicts(planner, interval, None);
    // What it said stays while the form goes.
    let conflict = signal(None);
    effect(move || {
        let next = conflicts.get();
        if peeks.is_open() {
            conflict.set(next);
        }
    });
    let choice = planner.has_calendar_choice();
    ui::quick_form(
        view()
            .gap_2()
            .child(ui::title_input(
                "calendar.field.title",
                "calendar.field.title_placeholder",
                peeks.title,
                || false,
                save,
            ))
            .child(view().px_2().child(ui::card_text(move || {
                draft()
                    .and_then(Draft::when)
                    .map(When::date_text)
                    .unwrap_or_default()
            })))
            .child(
                ui::switch_row("calendar.all_day", None, whole, move |next| {
                    if let Some(draft) = peeks.draft.get_untracked() {
                        peeks.revise(Draft {
                            all_day: next,
                            last: if next { draft.last } else { draft.first },
                            ..draft
                        });
                    }
                })
                .px_2(),
            )
            .child(when(
                move || !whole(),
                move || {
                    ui::quick_row(
                        tr("calendar.field.time"),
                        view()
                            .flex_row()
                            .items_center()
                            .gap_1p5()
                            .child(ui::time_input(
                                "calendar.field.start",
                                move || draft().map_or(0, |draft| draft.start),
                                || false,
                                move |minute| edit(Draft::starting, minute),
                            ))
                            .child(ui::card_detail("–"))
                            .child(ui::time_input(
                                "calendar.field.end",
                                move || draft().map_or(0, Draft::end),
                                || false,
                                move |minute| edit(Draft::ending, minute),
                            )),
                    )
                },
            ))
            .child(choice.then(|| {
                view()
                    .px_2()
                    .child(editor::calendar_select(planner, peeks.calendar, || false))
            }))
            .child(when(
                move || conflict.with(Option::is_some),
                move || {
                    view().px_2().child(
                        ui::card_detail(move || conflict.get().unwrap_or_default())
                            .number_of_lines(2),
                    )
                },
            )),
        ui::quick_actions(
            ui::sized_button(Variant::Ghost, ButtonSize::Sm, tr("calendar.more_options")).on_press(
                move || {
                    let Some(when) = peeks.draft.get_untracked().and_then(Draft::when) else {
                        return;
                    };
                    let edit = Edit::New {
                        when,
                        message: None,
                        title: peeks.title.get_untracked(),
                        calendar: peeks.calendar.get_untracked(),
                        failed: None,
                    };
                    peeks.close();
                    planner.edit(edit);
                },
            ),
            ui::quick_save("calendar.save_event")
                .disabled(blank)
                .on_press(save),
        ),
    )
}

/// The events of `date`: a press opens one's card in their place.
fn day_card(
    planner: Planner,
    schedule: Memo<Option<Shown>>,
    date: Date,
    anchor: ElementRef,
    first: ElementRef,
) -> impl IntoElement {
    let entries = computed(move || {
        schedule.with(|shown| {
            shown.as_ref().map_or_else(Vec::new, |shown| {
                shown.0.lines(date).cloned().collect::<Vec<_>>()
            })
        })
    });
    ui::day_card(
        move || model::day_title(date),
        ui::card_action(Icon::Maximize, "calendar.open_day", None)
            .element_ref(&first)
            .on_press(move || planner.show(Period::Day, date)),
        each(
            move || entries.get(),
            |entry: &Rc<Entry>| entry.key(),
            move |entry, _| {
                let look = events::look(planner, move || entry.get());
                let text = events::text(planner, move || entry.get(), Some(date));
                ui::day_card_event(text, move || look.get()).on_press(move |press: &PressEvent| {
                    planner.open_card(
                        Peek::Event(entry.get_untracked()),
                        anchor,
                        CardPlace::Beside,
                        press.clicks == 0,
                    );
                })
            },
        ),
    )
}

/// The card of the event `opened`, as the calendar has it now: an answer or
/// an Undo changes it under the card. `first` takes the keyboard where that
/// opened it.
fn event_card(
    planner: Planner,
    schedule: Memo<Option<Shown>>,
    opened: &Rc<Entry>,
    (first, keyboard): (ElementRef, bool),
) -> impl IntoElement {
    let key = opened.key();
    let own = events::movable(planner, opened);
    let opened = Rc::clone(opened);
    let entry = computed(move || {
        schedule
            .with(|shown| shown.as_ref().and_then(|shown| shown.0.find(key).cloned()))
            .unwrap_or_else(|| Rc::clone(&opened))
    });
    let arriving = stored(keyboard);
    view()
        .flex_shrink(1.0)
        .min_h(px(0.0))
        // The day's list gives way to a card in the same popover, which does
        // not open again.
        .on_layout(move |_: &Bounds<Points>| {
            if arriving.replace(false) {
                first.focus();
            }
        })
        .child(dynamic(move || {
            let entry = entry.get();
            Some(untracked(|| {
                card_contents(planner, &entry, own, first).into_element()
            }))
        }))
        .child(when(
            move || {
                let event = &entry.get().event;
                !own && event.message.is_some() && planner.answer(event).is_some()
            },
            move || answers(planner, entry),
        ))
}

fn card_contents(
    planner: Planner,
    entry: &Rc<Entry>,
    own: bool,
    first: ElementRef,
) -> impl IntoElement {
    let occurrence = Rc::clone(&entry.event);
    let when = entry.when();
    let recurring = occurrence.recurring;
    let edit = {
        let occurrence = Rc::clone(&occurrence);
        move || {
            planner.peeks.close_back();
            planner.open(Rc::clone(&occurrence));
        }
    };
    if own {
        bind_card_keys(planner, &["e"], edit.clone());
    }
    bind_card_keys(planner, &["backspace", "delete"], {
        let occurrence = Rc::clone(&occurrence);
        move || {
            if !own {
                moves::discard(planner, Rc::clone(&occurrence));
            } else if !recurring {
                // Which instances go is a question of the menu's.
                moves::delete(planner, Rc::clone(&occurrence), Scope::Series);
            }
        }
    });
    let actions = view()
        .flex_row()
        .gap_0p5()
        .child(occurrence.message.map(|message| {
            let occurrence = Rc::clone(&occurrence);
            let open = ui::card_action(Icon::MailOpen, "calendar.open_mail", None);
            let open = if own { open } else { open.element_ref(&first) };
            open.on_press(move || moves::open_mail(planner, message, &occurrence))
        }))
        .child(own.then(|| {
            ui::card_action(Icon::Pencil, "calendar.edit_event", Some("e"))
                .element_ref(&first)
                .on_press(edit)
        }))
        .child({
            let occurrence = Rc::clone(&occurrence);
            let reuse = ui::card_action(Icon::Copy, "calendar.reuse.action", None);
            let reuse = if !own && occurrence.message.is_none() {
                reuse.element_ref(&first)
            } else {
                reuse
            };
            reuse.on_press(move || {
                planner.peeks.close_back();
                editor::reuse::open(planner, &occurrence);
            })
        })
        .child((!own).then(|| {
            let occurrence = Rc::clone(&occurrence);
            ui::card_action(Icon::Trash, "calendar.delete", Some("backspace"))
                .on_press(move || moves::discard(planner, Rc::clone(&occurrence)))
        }))
        .child(own.then(|| {
            let occurrence = Rc::clone(&occurrence);
            if recurring {
                let (one, all) = (Rc::clone(&occurrence), occurrence);
                planner
                    .menu(ui::trailing_menu(ui::menu_trigger(
                        ButtonSize::Sm,
                        Icon::Trash,
                        tr("calendar.delete"),
                    )))
                    .child(ui::danger_menu_item(
                        None,
                        tr("calendar.delete_occurrence"),
                        move || moves::delete(planner, Rc::clone(&one), Scope::Occurrence),
                    ))
                    .child(ui::danger_menu_item(
                        None,
                        tr("calendar.delete_series"),
                        move || moves::delete(planner, Rc::clone(&all), Scope::Series),
                    ))
                    .into_element()
            } else {
                ui::card_action(Icon::Trash, "calendar.delete", Some("backspace"))
                    .on_press(move || {
                        moves::delete(planner, Rc::clone(&occurrence), Scope::Series);
                    })
                    .into_element()
            }
        }));
    let title = moves::titled(&occurrence.summary);
    let id = occurrence.calendar;
    view()
        .flex_shrink(1.0)
        .min_h(px(0.0))
        .child(ui::card_heading(
            move || planner.color(id),
            move || title.clone(),
            actions,
        ))
        .child(ui::card_body(facts(planner, &occurrence, when, own)))
}

/// Each of `keys` does `run` with the event of the open card, while nothing
/// lies over the calendar.
fn bind_card_keys(
    planner: Planner,
    keys: &'static [&'static str],
    run: impl Fn() + Clone + 'static,
) {
    let nav = ensure_nav();
    let free = computed(move || planner.in_front(nav));
    let once = KeyOptions {
        when: WhenKeys::NotEditing,
        ..Default::default()
    };
    effect(move || {
        if !free.get() {
            return;
        }
        for &key in keys {
            let run = run.clone();
            on_key_with(key, once, move |_| run());
        }
    });
}

/// What the card says about the event, line by line.
pub(super) fn facts(
    planner: Planner,
    occurrence: &Rc<CalendarOccurrence>,
    when: When,
    own: bool,
) -> impl IntoElement {
    let store = planner.store;
    let id = occurrence.event;
    let recurring = occurrence.recurring;
    // The full event has both the repeat rule and the zones the invitation
    // or imported file used. A moved occurrence can use a different zone.
    let original = resource(
        move || (recurring || !when.all_day).then(|| (id, store.calendar_revision())),
        move |(id, _), _| async move { store.calendar_event(id).await },
    );
    let shown = Rc::clone(occurrence);
    let elsewhere = dynamic(move || {
        let event = original.get().flatten()?;
        zone::other_clock(&event, &shown).map(ui::card_detail)
    });
    let repeats = move || {
        original.get().flatten().map_or_else(
            || nsh_core::t!("calendar.repeats"),
            |event| editor::repeat_text(&event),
        )
    };
    let hours = when.hours_text();
    let place = occurrence
        .location
        .clone()
        .filter(|place| !place.trim().is_empty());
    let notes = occurrence
        .description
        .clone()
        .filter(|notes| !notes.trim().is_empty());
    let reminders = occurrence
        .reminders
        .iter()
        .map(|reminder| editor::reminder_text(reminder.minutes_before))
        .collect::<Vec<_>>()
        .join(", ");
    let people = !occurrence.attendees.is_empty();
    let calendar = occurrence.calendar;
    view()
        .gap_2p5()
        .child(
            view()
                .flex_row()
                .items_start()
                .gap_1()
                .child(
                    view().flex_1().min_w(px(0.0)).child(ui::card_row(
                        Icon::Clock,
                        view()
                            .child(ui::card_text(move || when.date_text()))
                            .child((!hours.is_empty()).then(|| ui::card_detail(hours)))
                            .child(elsewhere)
                            .child(occurrence.transparent.then(|| {
                                ui::card_detail(nsh_core::t!("calendar.available.badge"))
                            })),
                    )),
                )
                .child(super::followup::button(planner, occurrence))
                .child(super::team::invite_button(planner, occurrence))
                .child(super::team::share_button(planner, occurrence)),
        )
        .child(recurring.then(|| ui::card_row(Icon::Repeat, ui::card_text(repeats))))
        .child(place.map(|place| place_row(store, place)))
        .child(super::team::action(planner, occurrence))
        .child(super::team::revision::action(planner, occurrence))
        .child((!reminders.is_empty()).then(|| ui::card_row(Icon::Bell, ui::card_text(reminders))))
        .child(occurrence.organizer.as_ref().map(|organizer| {
            ui::card_row(
                Icon::Account,
                ui::card_person(
                    named(organizer),
                    Some(nsh_core::t!("mail.reader.invitation.organizer")),
                    person(organizer),
                ),
            )
        }))
        .child(people.then(|| {
            ui::card_row(
                Icon::Users,
                view()
                    .gap_1()
                    .children(occurrence.attendees.iter().map(|attendee| {
                        let status = nsh_core::t!(moves::status_key(attendee.status));
                        let spoken = nsh_core::t!(
                            "calendar.field_value",
                            field = person(attendee),
                            value = &status
                        );
                        ui::card_person(named(attendee), Some(status), spoken)
                    })),
            )
        }))
        .child(notes.map(|notes| ui::card_row(Icon::FileText, ui::card_text(notes))))
        .child(ui::card_row(
            Icon::Calendar,
            view()
                .child(ui::card_text(move || {
                    planner
                        .calendar(calendar)
                        .map(|calendar| calendar.name)
                        .unwrap_or_default()
                }))
                .child((!own).then(|| ui::card_detail(tr("calendar.read_only")))),
        ))
}

/// The web address in `place`, which may have words around it.
fn link_in(place: &str) -> Option<String> {
    place
        .split_whitespace()
        .find(|word| word.starts_with("https://") || word.starts_with("http://"))
        .map(|word| word.trim_end_matches([',', ';']).to_owned())
}

/// Where the event is: a web address (a call to join) can be opened.
fn place_row(store: Store, place: String) -> impl IntoElement {
    let link = link_in(&place);
    ui::card_row(
        Icon::MapPin,
        view()
            .items_start()
            .gap_1()
            .child(ui::card_text(place).number_of_lines(if link.is_some() { 2 } else { 4 }))
            .child(link.map(|link| {
                ui::sized_icon_label_button(
                    Variant::Outline,
                    ButtonSize::Sm,
                    Icon::ExternalLink,
                    tr("calendar.open_link"),
                )
                .on_press(move || open_link(store, link.clone()))
            })),
    )
}

/// Opens a link of an event as one of its message's: a doubtful one asks
/// first, a dangerous one never opens.
fn open_link(store: Store, link: String) {
    store.run_operation(async move {
        // The person sees the address itself, which no other text disguises.
        let url = match inspect_link(&link, "", None) {
            LinkDecision::Open(url) => url,
            LinkDecision::Confirm { url, .. } => {
                let sure = ui::confirm_text(
                    nsh_core::t!("calendar.open_link_title"),
                    url.clone(),
                    "calendar.open_link",
                )
                .await;
                match sure {
                    Ok(true) => url,
                    Ok(false) => return,
                    Err(error) => return store.report("notifications.open_link", error),
                }
            }
            LinkDecision::Mailto(_) | LinkDecision::Phone { .. } | LinkDecision::Blocked => {
                return store.report(
                    "notifications.open_link",
                    Message::Label("mail.reader.link_blocked"),
                );
            }
        };
        if !open_url(url).await {
            store.report("notifications.open_link", Message::MailOperation);
        }
    });
}

/// Who `participant` is to people who know them: their name, else their
/// address.
fn named(participant: &Participant) -> String {
    participant
        .name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map_or_else(|| participant.address.clone(), str::to_owned)
}

pub(super) fn person(participant: &Participant) -> String {
    let name = named(participant);
    if name == participant.address {
        name
    } else {
        format!("{name} <{}>", participant.address)
    }
}

/// The answers an invitation takes, the one given picked.
fn answers(planner: Planner, entry: Memo<Rc<Entry>>) -> impl IntoElement {
    let store = planner.store;
    let owner = Owner::current();
    // A series reply may leave this meeting's individual answer in place.
    let answered = computed(move || planner.answer(&entry.get().event));
    let replies = computed(move || {
        planner
            .pending_reply(&entry.get().event)
            .into_iter()
            .collect::<Vec<_>>()
    });
    let recurring = entry.get_untracked().event.recurring;
    let current = planner.calendar_guard(entry.get_untracked().event.calendar);
    let sending = signal(None::<InvitationResponse>);
    let respond = move |response: InvitationResponse| {
        let occurrence = Rc::clone(&entry.get_untracked().event);
        sending.set(Some(response));
        store.run_operation(async move {
            moves::answer(planner, occurrence, response, current).await;
            if owner.is_live() {
                sending.set(None);
            }
        });
    };
    ui::card_footer(
        view()
            .flex_1()
            .min_w(px(0.0))
            .gap_1()
            .child(crate::pages::reply_delivery(store, replies, recurring))
            .child(
                view()
                    .flex_row()
                    .gap_1p5()
                    .children(moves::ANSWERS.into_iter().map(move |(response, key)| {
                        let given = move || {
                            replies.with(|rows| {
                                rows.first().map_or_else(
                                    || answered.get() == Some(response.into()),
                                    |item| item.reply.response == response,
                                )
                            })
                        };
                        ui::card_answer(key, given)
                            .busy(move || sending.get() == Some(response))
                            .disabled(move || {
                                sending.with(Option::is_some)
                                    || replies
                                        .with(|rows| rows.iter().any(|item| !item.can_replace()))
                            })
                            .on_press(move || {
                                if !untracked(given) {
                                    respond(response);
                                }
                            })
                    })),
            ),
    )
}
