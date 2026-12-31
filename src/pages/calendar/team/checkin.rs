//! A private, one-person email for an RSVP that is still missing here.
//! Neither the attendee list nor the calendar proves delivery.

use fluxmail_proto::Correspondent;

use super::*;

pub(super) struct CheckIn {
    pub(super) guests: Rc<Vec<Correspondent>>,
    senders: Vec<usize>,
    starts: i64,
}

impl CheckIn {
    pub(super) fn offer(review: &Review, event: &CalendarOccurrence, now: i64) -> Option<Self> {
        let account = review.invitation_account?;
        let identity = review.confirmed_organizer?;
        let (starts, _) = When::of(event).instants()?;
        if event.status == EventStatus::Cancelled
            || starts <= now
            || event.recurring
            || event.instance != event.start
        {
            return None;
        }
        let organizer = mailbox_key(&event.organizer.as_ref()?.address)?;
        let senders: Vec<_> = review
            .senders
            .iter()
            .enumerate()
            .filter(|(_, from)| {
                from.account == account
                    && from.identity == identity
                    && mailbox_key(&from.address).is_some_and(|address| address == organizer)
            })
            .map(|(index, _)| index)
            .collect();
        if senders.is_empty() {
            return None;
        }
        let guests: Vec<_> = review
            .roster
            .people
            .iter()
            .filter(|person| person.can_check_in())
            .map(|person| person.mail.clone())
            .collect();
        (!guests.is_empty()).then(|| Self {
            guests: Rc::new(guests),
            senders,
            starts,
        })
    }

    pub(super) fn form(
        &self,
        planner: Planner,
        event: Rc<CalendarOccurrence>,
        snapshot: Rc<Review>,
        opened: Signal<bool>,
    ) -> impl IntoElement {
        let store = planner.store;
        let owner = Owner::current();
        let current = planner.calendar_guard(event.calendar);
        let title = moves::titled(&clean(&event.summary));
        let sender = signal(match self.senders.as_slice() {
            [only] => Some(*only),
            _ => None,
        });
        let busy = signal(false);
        let error = signal(None::<Message>);
        let selected = signal(None::<usize>);
        let guest = {
            let guests = Rc::clone(&self.guests);
            computed(move || selected.get().and_then(|index| guests.get(index).cloned()))
        };
        let recent = {
            let event = Rc::clone(&event);
            let account = snapshot.invitation_account;
            computed(move || {
                let guest = guest.get()?;
                let now = ui::now_seconds()?.max(planner.now());
                store.recent_check_in(account?, &event, &guest.address, now)
            })
        };
        let header = ui::dialog_body()
            .gap_2p5()
            .child(ui::caption(title.clone()))
            .child(ui::note(snapshot.time.clone()))
            .child(sender_field(
                &snapshot,
                sender,
                busy,
                false,
                Some(&self.senders),
            ))
            .child(ui::note(tr("calendar.team.checkin.scope")))
            .child(ui::caption(tr("calendar.team.checkin.choose")));
        let guests = Rc::clone(&self.guests);
        let list = nsh_core::element::list(guests.len(), move |at| {
            let guests = Rc::clone(&guests);
            let row = computed(move || guests.get(at.index()).cloned());
            view().px_3().child(ui::composer::recipient_choice_row(
                move || row.get().map(|who| who.address).unwrap_or_default(),
                move || {
                    row.get()
                        .and_then(|who| who.name)
                        .unwrap_or_else(|| nsh_core::t!("calendar.team.checkin.pending"))
                },
                move || selected.get() == Some(at.index()),
                move || busy.get(),
                move || {
                    let index = untracked(|| at.index());
                    selected.update(|picked| *picked = (*picked != Some(index)).then_some(index));
                    error.set(None);
                },
            ))
        })
        .header(header)
        .estimated_item_size(px(52.0))
        .flex_1()
        .min_h(px(0.0));
        let allowed = self.senders.clone();
        let starts = self.starts;
        let disabled = move || busy.get() || sender.get().is_none() || guest.get().is_none();
        let nav = ensure_nav();
        let write = move || {
            if untracked(disabled) {
                return;
            }
            let Some(from) = sender
                .get_untracked()
                .filter(|index| allowed.contains(index))
                .and_then(|index| snapshot.senders.get(index))
                .cloned()
            else {
                return;
            };
            let Some(to) = guest.get_untracked() else {
                return;
            };
            let event = Rc::clone(&event);
            let snapshot = Rc::clone(&snapshot);
            let title = title.clone();
            let seen = recent.get_untracked();
            busy.set(true);
            error.set(None);
            store.run_operation(async move {
                let prepare = async {
                    if review(store, &event, false).await? != *snapshot
                        || !owner.is_live()
                        || !current()
                        || !store.sender_current(&from)
                    {
                        return Err(CHANGED);
                    }
                    let now = ui::now_seconds()
                        .filter(|now| *now < starts)
                        .ok_or(CHANGED)?;
                    let Some(previous) = store
                        .recent_check_in(from.account, &event, &to.address, now)
                        .or(seen)
                    else {
                        return Ok(Some(now));
                    };
                    // Focus the exact tab without changing its edited text.
                    let found = batch(|| {
                        let found = nav.focus_composer(|id| id == previous);
                        if found {
                            planner.meeting_mail.set(None);
                        }
                        found
                    });
                    if found {
                        return Ok(None);
                    }
                    let another = ui::confirm_text(
                        nsh_core::t!("calendar.team.checkin.repeat"),
                        nsh_core::t!(
                            "calendar.team.checkin.repeat_hint",
                            address = to.address.clone()
                        ),
                        "calendar.team.checkin.another",
                    )
                    .await?;
                    if !another || !owner.is_live() || !current() {
                        return Ok(None);
                    }
                    // A reply may have arrived while the warning was open.
                    if review(store, &event, false).await? != *snapshot {
                        return Err(CHANGED);
                    }
                    ui::now_seconds()
                        .filter(|now| *now < starts)
                        .map(Some)
                        .ok_or(CHANGED)
                }
                .await;
                if !owner.is_live() {
                    return;
                }
                busy.set(false);
                if !current() || !store.sender_current(&from) {
                    error.set(Some(CHANGED));
                    return;
                }
                match prepare {
                    Ok(Some(now)) => batch(|| {
                        let subject =
                            nsh_core::t!("calendar.team.checkin.subject", title = title.clone());
                        let text = nsh_core::t!(
                            "calendar.team.checkin.text",
                            title = title,
                            time = snapshot.time.clone()
                        );
                        let account = from.account;
                        let address = to.address.clone();
                        planner.meeting_mail.set(None);
                        let id = nav.open_work_draft(from, vec![to], subject, text, Vec::new());
                        store.remember_check_in(account, &event, &address, now, id);
                    }),
                    Ok(None) => {}
                    Err(issue) => error.set(Some(issue)),
                }
            });
        };
        view()
            .flex_1()
            .min_h(px(0.0))
            .child(list)
            .child(dynamic(move || {
                let to = guest.get()?;
                Some(
                    view()
                        .px_5()
                        .py_2()
                        .gap_1()
                        .child(ui::caption(nsh_core::t!(
                            "calendar.team.checkin.to",
                            address = to.address
                        )))
                        .child(
                            recent
                                .get()
                                .map(|_| ui::note(tr("calendar.team.checkin.recent"))),
                        ),
                )
            }))
            .child(dynamic(move || {
                error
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
                        ui::button(Variant::Ghost, tr("nav.back"))
                            .disabled(move || busy.get())
                            .on_press(move || opened.set(false)),
                    )
                    .child(
                        ui::button(Variant::Primary, move || {
                            nsh_core::t!(if recent.get().is_some() {
                                "calendar.team.checkin.review"
                            } else {
                                "calendar.team.checkin.write"
                            })
                        })
                        .disabled(disabled)
                        .busy(move || busy.get())
                        .on_press(write),
                    ),
            ))
    }
}
