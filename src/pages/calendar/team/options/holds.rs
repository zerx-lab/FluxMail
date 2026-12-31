//! Private holds are independent of the ordinary message draft. Choosing an
//! option keeps just that time and opens a new unsent invitation.
use super::*;
use fluxmail_proto::{CalendarHold, CalendarSlot, EmailAddress};

const CHANGED: Message = Message::Label("calendar.hold.changed");

fn zone() -> String {
    ui::calendar_zone(&ui::local_zone()).unwrap_or_else(|| "UTC".to_owned())
}

fn stamp(second: i64) -> Option<String> {
    let date = Timestamp::from_second(second)
        .ok()?
        .to_zoned_datetime(ui::local_zone());
    Some(nsh_core::t!(
        "calendar.zone.date",
        date = model::day_title(date.date()),
        time = ui::wall_time(date.time())
    ))
}

#[derive(Clone, Copy)]
pub(super) struct Reservation {
    pub(super) enabled: Signal<bool>,
    label: Signal<String>,
    longer: Signal<bool>,
}

impl Reservation {
    pub(super) fn new() -> Self {
        Self {
            enabled: signal(false),
            label: signal(String::new()),
            longer: signal(false),
        }
    }

    pub(super) fn controls(self, state: Selection) -> impl IntoElement {
        let locked = move || state.busy.get();
        view()
            .gap_2()
            .child(
                ui::switch_row(
                    "calendar.hold.toggle",
                    None,
                    move || self.enabled.get(),
                    move |on| self.enabled.set(on),
                )
                .disabled(locked),
            )
            .child(when(
                move || self.enabled.get(),
                move || {
                    view()
                        .gap_2()
                        .child(ui::note(tr("calendar.hold.help")))
                        .child(
                            ui::text_field("calendar.hold.label", self.label)
                                .placeholder("calendar.team.options.subject")
                                .disabled(locked),
                        )
                        .child(
                            ui::switch_row(
                                "calendar.hold.longer",
                                None,
                                move || self.longer.get(),
                                move |on| self.longer.set(on),
                            )
                            .disabled(locked),
                        )
                },
            ))
    }

    pub(super) async fn create(
        self,
        planner: Planner,
        sender: &ComposeSender,
        choices: &[Choice],
    ) -> Result<(), Message> {
        let store = planner.store;
        let now = ui::now_seconds().ok_or(STALE)?;
        let label = self.label.get_untracked();
        let label = label.trim();
        if label.chars().count() > 100 || label.chars().any(char::is_control) {
            return Err(Message::Label("calendar.hold.label_error"));
        }
        let slots = choices
            .iter()
            .map(|choice| choice.slot.reservation())
            .collect::<Option<Vec<_>>>()
            .ok_or(STALE)?;
        let days = if self.longer.get_untracked() { 3 } else { 1 };
        let deadline = now.saturating_add(days * 86_400);
        // Meetings are ordered by start, but their private gaps can overlap.
        let expires = slots
            .iter()
            .map(|slot| slot.span().1)
            .max()
            .ok_or(STALE)?
            .min(deadline);
        let hold = CalendarHold {
            id: 0,
            account: sender.account,
            identity: sender.identity,
            sender: EmailAddress::parse(&sender.address).map_err(|_| STALE)?,
            mailbox: store.sender_fingerprint(sender)?,
            label: if label.is_empty() {
                nsh_core::t!("calendar.team.options.subject")
            } else {
                label.to_owned()
            },
            expires,
            slots,
        };
        store
            .hold_calendar_times(hold, zone())
            .await
            .map_err(|_| CHANGED)
    }
}

fn time(slot: CalendarSlot) -> Option<String> {
    meeting_time(When {
        start: slot.start,
        end: slot.end,
        all_day: false,
    })
}

fn invitation(slot: CalendarSlot) -> NewInvitation {
    let at = |seconds| EventTime {
        seconds,
        zone: EventZone::Utc,
        all_day: false,
    };
    NewInvitation {
        uid: None,
        method: InvitationMethod::Request,
        sequence: 0,
        summary: None,
        location: None,
        description: None,
        recurrence: None,
        attendees: Vec::new(),
        start: at(slot.start),
        end: Some(at(slot.end)),
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Decision {
    Choose(CalendarSlot),
    Release,
}

#[derive(Clone, Copy)]
struct ReviewHold {
    // Confirmation rows are rebuilt when the engine publishes the changed
    // reservation. Only closing the dialog should cancel the draft handoff.
    owner: Owner,
    nav: crate::nav::Nav,
    planner: Planner,
    state: Selection,
    // Remember the exact snapshot behind the confirmation. If the source
    // changes, never let an old button act on a different reservation.
    decision: Signal<Option<(Rc<CalendarHold>, Decision)>>,
    index: Signal<usize>,
}

impl ReviewHold {
    fn clear(self) {
        self.decision.set(None);
        self.state.error.set(None);
    }

    fn accept(self, hold: Rc<CalendarHold>, decision: Decision) {
        if self.state.busy.get_untracked() || self.decision.with_untracked(|pending| {
            !matches!(pending, Some((held,chosen)) if held==&hold && *chosen==decision)
        }) {return;}
        let owner = self.owner;
        let nav = self.nav;
        let store = self.planner.store;
        self.state.busy.set(true);
        self.state.error.set(None);
        store.run_operation(async move {
            let result = async {
                let now = ui::now_seconds().ok_or(CHANGED)?;
                if hold.expires <= now {
                    return Err(CHANGED);
                }
                let selected = match decision {
                    Decision::Choose(slot) => {
                        if slot.span().0 < now {
                            return Err(CHANGED);
                        }
                        let from = store
                            .compose_senders()
                            .await?
                            .into_iter()
                            .find(|sender| {
                                sender.account == hold.account
                                    && sender.identity == hold.identity
                                    && sender.address.as_ref() == hold.sender.as_str()
                            })
                            .ok_or(CHANGED)?;
                        if store.sender_fingerprint(&from)? != hold.mailbox {
                            return Err(CHANGED);
                        }
                        Some((slot, from))
                    }
                    Decision::Release => None,
                };
                if !owner.is_live() {
                    return Err(CHANGED);
                }
                let choice = selected.as_ref().map(|(slot, _)| (slot.start, zone()));
                store
                    .decide_calendar_hold((*hold).clone(), choice)
                    .await
                    .map_err(|_| CHANGED)?;
                Ok::<_, Message>(selected)
            }
            .await;
            if !owner.is_live() {
                return;
            }
            self.state.busy.set(false);
            self.clear();
            match result {
                Ok(Some((slot, from))) if store.sender_current(&from) => {
                    batch(|| {
                        self.planner.meeting_mail.set(None);
                        nav.open_meeting_draft(
                            from,
                            nsh_core::t!("calendar.hold.subject"),
                            invitation(slot),
                            crate::nav::MeetingSource::Hold(hold.id),
                        );
                    });
                }
                Ok(Some(_)) => self.state.error.set(Some(STALE)),
                Ok(None) => self.index.set(0),
                Err(issue) => self.state.error.set(Some(issue)),
            }
        });
    }

    fn confirmation(self, hold: Rc<CalendarHold>, action: Decision) -> impl IntoElement {
        let locked = move || self.state.busy.get();
        let (hint, label) = match action {
            Decision::Release => (
                nsh_core::t!("calendar.hold.release_hint"),
                "calendar.hold.release",
            ),
            Decision::Choose(slot) => (
                nsh_core::t!(
                    "calendar.hold.choose_hint",
                    time = time(slot).unwrap_or_default()
                ),
                "calendar.hold.draft",
            ),
        };
        view()
            .gap_2()
            .child(ui::note(hint))
            .child(
                ui::button(Variant::Primary, tr(label))
                    .disabled(locked)
                    .on_press(move || self.accept(Rc::clone(&hold), action)),
            )
            .child(
                ui::button(Variant::Ghost, tr("common.cancel"))
                    .disabled(locked)
                    .on_press(move || self.clear()),
            )
    }

    fn group(self, hold: Rc<CalendarHold>, total: usize, index: usize) -> impl IntoElement {
        let locked = move || self.state.busy.get();
        let title = nsh_core::t!(
            "calendar.hold.group",
            label = hold.label.clone(),
            sender = hold.sender.to_string()
        );
        let expiry = nsh_core::t!(
            "calendar.hold.until",
            end = stamp(hold.expires).unwrap_or_default()
        );
        view()
            .gap_2()
            .child(when(
                move || total > 1,
                move || {
                    view()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .child(
                            ui::icon_button(Icon::ChevronLeft, "calendar.hold.previous")
                                .disabled(move || locked() || index == 0)
                                .on_press(move || {
                                    self.clear();
                                    self.index.set(index.saturating_sub(1));
                                }),
                        )
                        .child(ui::caption(move || {
                            nsh_core::t!("calendar.hold.position", index = index + 1, total = total)
                        }))
                        .child(
                            ui::icon_button(Icon::ChevronRight, "calendar.hold.next")
                                .disabled(move || locked() || index + 1 >= total)
                                .on_press(move || {
                                    self.clear();
                                    self.index.set(index + 1);
                                }),
                        )
                },
            ))
            .child(ui::note(title))
            .child(ui::caption(expiry))
            .child(dynamic(move || {
                if let Some((snapshot, action)) = self.decision.get()
                    && snapshot == hold
                {
                    return self.confirmation(snapshot, action).into_element();
                }
                let single = hold.slots.len() == 1;
                let release = Rc::clone(&hold);
                let now = self.planner.now();
                view()
                    .gap_2()
                    .child(ui::note(tr(if single {
                        "calendar.hold.decided"
                    } else {
                        "calendar.hold.review"
                    })))
                    .children(hold.slots.iter().filter_map(|&slot| {
                        let label = time(slot)?;
                        if single || slot.span().0 < now {
                            return Some(ui::caption(label).into_element());
                        }
                        let held = Rc::clone(&hold);
                        Some(
                            view()
                                .gap_1()
                                .child(ui::caption(label.clone()))
                                .child(
                                    ui::button(Variant::Outline, tr("calendar.hold.pick"))
                                        .accessibility_label(move || {
                                            Some(SharedString::from(nsh_core::t!(
                                                "calendar.hold.pick_named",
                                                time = label.clone()
                                            )))
                                        })
                                        .disabled(locked)
                                        .on_press(move || {
                                            self.decision.set(Some((
                                                Rc::clone(&held),
                                                Decision::Choose(slot),
                                            )))
                                        }),
                                )
                                .into_element(),
                        )
                    }))
                    .child(
                        ui::button(Variant::Ghost, tr("calendar.hold.remove"))
                            .disabled(locked)
                            .on_press(move || {
                                self.decision
                                    .set(Some((Rc::clone(&release), Decision::Release)))
                            }),
                    )
                    .into_element()
            }))
    }
}

pub(super) fn current(planner: Planner, state: Selection) -> impl IntoElement {
    let store = planner.store;
    let found = resource(
        move || Some(store.calendar_revision()),
        move |_, _| async move { store.calendar_holds().await },
    );
    let opened = signal(false);
    let review = ReviewHold {
        owner: Owner::current(),
        nav: ensure_nav(),
        planner,
        state,
        decision: signal(None),
        index: signal(0),
    };
    dynamic(move || {
        if found.loading() {
            return None;
        }
        if found.error().is_some() {
            return Some(
                ui::retry_state("calendar.load_failed", move || found.refetch()).into_element(),
            );
        }
        let now = planner.now();
        let groups = found
            .get()?
            .into_iter()
            .filter(|hold| hold.expires > now)
            .collect::<Vec<_>>();
        let total = groups.len();
        let index = review.index.get().min(total.saturating_sub(1));
        let group = Rc::new(groups.get(index)?.clone());
        Some(
            view()
                .gap_2()
                .child(
                    ui::button(Variant::Outline, move || {
                        nsh_core::t!("calendar.hold.open", count = total)
                    })
                    .disabled(move || state.busy.get() || state.count() != 0)
                    .on_press(move || {
                        review.clear();
                        opened.update(|open| *open = !*open);
                    }),
                )
                .child(when(
                    move || opened.get() && state.count() == 0,
                    move || review.group(Rc::clone(&group), total, index),
                ))
                .into_element(),
        )
    })
}
