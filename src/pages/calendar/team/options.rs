//! Offer several openings in an ordinary draft. Only the chosen dates and
//! times leave this dialog. Optional reservations remain private on this device.

mod holds;

use super::*;
use crate::pages::calendar::editor::free::{self, Slot};

const MIN: usize = 2;
const MAX: usize = 5;
const STALE: Message = Message::Label("calendar.team.options.changed");

#[derive(PartialEq)]
struct Sources {
    senders: Vec<ComposeSender>,
    labels: Vec<String>,
}

async fn sources(store: Store) -> Result<Rc<Sources>, Message> {
    let senders = store.compose_senders().await?;
    let labels = sender_labels(&senders, &store.accounts());
    Ok(Rc::new(Sources { senders, labels }))
}

pub(super) fn dialog(planner: Planner) -> impl IntoElement {
    mail_dialog(
        planner,
        "calendar.team.options.open",
        620.0,
        move || sources(planner.store),
        move |snapshot| {
            (!snapshot.senders.is_empty()).then(|| form(planner, snapshot).into_element())
        },
    )
}

#[derive(Clone, PartialEq)]
struct Choice {
    slot: Slot,
    time: String,
}

impl Choice {
    fn line(&self, index: usize) -> String {
        nsh_core::t!(
            "calendar.team.options.line",
            number = index + 1,
            time = self.time.clone()
        )
    }
}

fn add(choices: &mut Vec<Choice>, next: Choice) {
    let when = next.slot.when;
    if choices.len() >= MAX
        || choices.iter().any(|option| {
            let picked = option.slot.when;
            picked.start < when.end && when.start < picked.end
        })
    {
        return;
    }
    choices.push(next);
    choices.sort_unstable_by_key(|choice| choice.slot.when.start);
}

#[derive(Clone, Copy)]
struct Selection {
    choices: Signal<Vec<Choice>>,
    review: Signal<bool>,
    busy: Signal<bool>,
    error: Signal<Option<Message>>,
    conflicts: Signal<Vec<i64>>,
}

impl Selection {
    fn count(self) -> usize {
        self.choices.with(Vec::len)
    }

    fn picker(self, planner: Planner) -> impl IntoElement {
        let picked = computed(move || {
            self.choices
                .with(|choices| choices.iter().map(|choice| choice.slot.clone()).collect())
        });
        ui::dialog_body()
            .gap_2()
            .child(holds::current(planner, self))
            .child(ui::note(tr("calendar.team.options.pick")))
            .child(free::options(
                planner,
                picked,
                self.review,
                move || self.busy.get() || self.count() >= MAX,
                move |slot| {
                    let Some(time) = option_time(&slot) else {
                        self.error.set(Some(STALE));
                        return;
                    };
                    batch(|| {
                        self.choices
                            .update(|choices| add(choices, Choice { slot, time }));
                        self.error.set(None);
                        if self.count() == MAX {
                            self.review.set(true);
                        }
                    });
                },
            ))
    }

    fn rows(self) -> impl IntoElement {
        dynamic(move || {
            // Bounded by the five choices in the final email.
            view()
                .gap_2()
                .children(
                    self.choices
                        .get()
                        .into_iter()
                        .enumerate()
                        .map(move |(index, choice)| {
                            let start = choice.slot.when.start;
                            let line = choice.line(index);
                            let time = choice.time;
                            view()
                                .flex_row()
                                .items_center()
                                .gap_2()
                                .child(
                                    view()
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .child(ui::caption(line))
                                        .child(when(
                                            move || {
                                                self.conflicts.with(|times| times.contains(&start))
                                            },
                                            || {
                                                ui::inline_error(tr(
                                                    "calendar.team.options.unavailable",
                                                ))
                                            },
                                        )),
                                )
                                .child(
                                    ui::sized_icon_button(ButtonSize::Md, Icon::Trash, move || {
                                        nsh_core::t!(
                                            "calendar.team.options.remove",
                                            time = time.clone()
                                        )
                                    })
                                    .disabled(move || self.busy.get())
                                    .on_press(move || {
                                        batch(|| {
                                            self.choices.update(|choices| {
                                                choices
                                                    .retain(|entry| entry.slot.when.start != start)
                                            });
                                            self.conflicts.update(|times| {
                                                times.retain(|time| *time != start)
                                            });
                                            self.error.set(None);
                                            if self.count() < MIN {
                                                self.review.set(false);
                                            }
                                        });
                                    }),
                                )
                        }),
                )
        })
    }
}

/// Query only the selected intervals, even when weeks apart. A meeting
/// scheduled since the picker loaded can also fill one of the private gaps.
async fn conflicts(
    planner: Planner,
    choices: &[Choice],
    snapshot: &Sources,
    owner: Owner,
) -> Result<Vec<i64>, Message> {
    let store = planner.store;
    let revision = store.calendar_revision();
    if !store
        .calendars()
        .await?
        .iter()
        .any(|calendar| calendar.enabled)
    {
        return Err(Message::Label("calendar.free.hidden"));
    }
    let mut stale = Vec::new();
    for choice in choices {
        if !owner.is_live() {
            return Err(STALE);
        }
        if !choice.slot.available_to_offer(planner, owner).await? {
            stale.push(choice.slot.when.start);
        }
    }
    if !owner.is_live()
        || sources(store).await?.as_ref() != snapshot
        || !owner.is_live()
        || revision != store.calendar_revision()
    {
        return Err(STALE);
    }
    let now = ui::now_seconds().ok_or(STALE)?;
    for choice in choices {
        let when = choice.slot.when;
        if !choice.slot.upcoming(now) || option_time(&choice.slot).as_ref() != Some(&choice.time) {
            stale.push(when.start);
        }
    }
    Ok(stale)
}

fn form(planner: Planner, snapshot: Rc<Sources>) -> impl IntoElement {
    let nav = ensure_nav();
    let owner = Owner::current();
    let sender = signal((snapshot.senders.len() == 1).then_some(0_usize));
    let state = Selection {
        choices: signal(Vec::new()),
        review: signal(false),
        busy: signal(false),
        error: signal(None),
        conflicts: signal(Vec::new()),
    };
    let reviewing = move || state.review.get();
    let busy = move || state.busy.get();
    let reservation = holds::Reservation::new();
    let pick = state.picker(planner);
    let check = ui::dialog_body()
        .gap_3()
        .child(sender_menu(
            &snapshot.labels,
            sender,
            state.busy,
            "compose.from",
            None,
        ))
        .child(ui::note(move || {
            if state.count() < MIN {
                nsh_core::t!("calendar.team.options.more")
            } else {
                nsh_core::t!("calendar.team.options.scope")
            }
        }))
        .child(state.rows())
        .child(reservation.controls(state));
    let disabled = move || {
        busy()
            || !(MIN..=MAX).contains(&state.count())
            || sender.get().is_none()
            || state.conflicts.with(|times| !times.is_empty())
    };
    let write = move || {
        if !untracked(reviewing) || untracked(disabled) {
            return;
        }
        let Some(from) = sender
            .get_untracked()
            .and_then(|index| snapshot.senders.get(index))
            .cloned()
        else {
            return;
        };
        let choices = state.choices.get_untracked();
        let snapshot = Rc::clone(&snapshot);
        state.error.set(None);
        state.busy.set(true);
        planner.store.run_operation(async move {
            let checked = conflicts(planner, &choices, &snapshot, owner).await;
            if !owner.is_live() {
                return;
            }
            state.busy.set(false);
            match checked {
                Err(issue) => return state.error.set(Some(issue)),
                Ok(times) if !times.is_empty() => return state.conflicts.set(times),
                Ok(_) => {}
            }
            if reservation.enabled.get_untracked() {
                state.busy.set(true);
                let saved = reservation.create(planner, &from, &choices).await;
                if !owner.is_live() {
                    return;
                }
                state.busy.set(false);
                if let Err(issue) = saved {
                    state.error.set(Some(issue));
                    return;
                }
                if !planner.store.sender_current(&from) {
                    state.error.set(Some(STALE));
                    return;
                }
            }
            let times = choices
                .iter()
                .enumerate()
                .map(|(index, option)| option.line(index))
                .collect::<Vec<_>>()
                .join("\n");
            let subject = nsh_core::t!("calendar.team.options.subject");
            let text = nsh_core::t!("calendar.team.options.text", times = times);
            let text = time_note(
                text,
                choices.iter().any(|item| item.slot.other_time().is_some()),
            );
            batch(|| {
                planner.meeting_mail.set(None);
                nav.open_work_draft(from, Vec::new(), subject, text, Vec::new());
            });
        });
    };
    view()
        .flex_1()
        .min_h(px(0.0))
        .child(
            scroll()
                .flex_1()
                .min_h(px(0.0))
                .style_when(reviewing, |style| style.hidden())
                .child(pick),
        )
        .child(
            scroll()
                .flex_1()
                .min_h(px(0.0))
                .style_when(move || !reviewing(), |style| style.hidden())
                .child(check),
        )
        .child(dynamic(move || {
            state
                .error
                .get()
                .map(|issue| view().px_5().py_2().child(ui::inline_error(issue.text())))
        }))
        .child(ui::dialog_footer(
            view()
                .flex_1()
                .flex_row()
                .justify_between()
                .items_center()
                .gap_2()
                .child(
                    ui::button(Variant::Ghost, move || {
                        if reviewing() {
                            nsh_core::t!("calendar.team.options.back")
                        } else {
                            nsh_core::t!("common.cancel")
                        }
                    })
                    .disabled(move || busy() || (reviewing() && state.count() >= MAX))
                    .on_press(move || {
                        if untracked(reviewing) {
                            state.error.set(None);
                            state.review.set(false);
                        } else {
                            planner.meeting_mail.set(None);
                        }
                    }),
                )
                .child(dynamic(move || {
                    if reviewing() {
                        ui::button(Variant::Primary, move || {
                            if reservation.enabled.get() {
                                nsh_core::t!("calendar.hold.write")
                            } else {
                                nsh_core::t!("calendar.team.options.write")
                            }
                        })
                        .disabled(disabled)
                        .busy(busy)
                        .on_press(write.clone())
                        .into_element()
                    } else {
                        ui::button(Variant::Primary, move || {
                            nsh_core::t!("calendar.team.options.review", count = state.count())
                        })
                        .disabled(move || state.count() == 0)
                        .on_press(move || state.review.set(true))
                        .into_element()
                    }
                })),
        ))
}
