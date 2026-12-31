//! Suggest a time to the organizer in ordinary mail. A suggestion neither
//! changes the event nor sends an iTIP response.

use fluxmail_proto::Correspondent;

use super::*;
use crate::pages::calendar::editor::free::{self, Slot};

#[derive(Clone)]
pub(super) struct Proposal {
    organizer: Correspondent,
    senders: Vec<usize>,
}

impl Proposal {
    pub(super) fn offer(review: &Review, event: &CalendarOccurrence, now: i64) -> Option<Self> {
        let account = review.invitation_account?;
        if event.all_day
            || event.start <= now
            || event.status == EventStatus::Cancelled
            || !(1..=86_400).contains(&event.end.saturating_sub(event.start))
        {
            return None;
        }
        let people = &review.roster.people;
        let organizer = people.iter().find(|person| person.external_organizer())?;
        let invited: HashSet<_> = people
            .iter()
            .filter(|person| person.can_propose())
            .filter_map(|person| mailbox_key(&person.mail.address))
            .collect();
        let senders: Vec<_> = review
            .senders
            .iter()
            .enumerate()
            .filter(|(_, from)| {
                from.account == account
                    && mailbox_key(&from.address).is_some_and(|key| invited.contains(&key))
            })
            .map(|(index, _)| index)
            .collect();
        (!senders.is_empty()).then(|| Self {
            organizer: organizer.mail.clone(),
            senders,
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
        let nav = ensure_nav();
        let owner = Owner::current();
        let title = moves::titled(&clean(&event.summary));
        let original = When::of(&event);
        let sender = signal(match self.senders.as_slice() {
            [only] => Some(*only),
            _ => None,
        });
        let busy = signal(false);
        let error = signal(None::<Message>);
        let chosen = signal(None::<(Slot, String)>);
        let choosing = move || chosen.with(Option::is_none);
        let content = ui::dialog_body()
            .gap_2p5()
            .child(ui::caption(title.clone()))
            .child(ui::note(nsh_core::t!(
                "calendar.team.proposal.current",
                time = snapshot.time.clone()
            )))
            .child(sender_field(
                &snapshot,
                sender,
                busy,
                false,
                Some(&self.senders),
            ))
            .child(ui::caption(nsh_core::t!(
                "calendar.team.proposal.to",
                address = self.organizer.address.clone()
            )))
            .child(ui::note(tr("calendar.team.proposal.scope")))
            .child(when(
                move || !choosing(),
                move || {
                    view()
                        .gap_2()
                        .child(ui::caption(move || {
                            chosen.with(|selection| {
                                selection
                                    .as_ref()
                                    .map(|(_, time)| {
                                        nsh_core::t!(
                                            "calendar.team.proposal.selected",
                                            time = time.clone()
                                        )
                                    })
                                    .unwrap_or_default()
                            })
                        }))
                        .child(
                            ui::button(Variant::Outline, tr("calendar.team.proposal.change"))
                                .disabled(move || busy.get())
                                .on_press(move || {
                                    error.set(None);
                                    chosen.set(None);
                                }),
                        )
                },
            ))
            .child(
                view()
                    .style_when(move || !choosing(), |s| s.hidden())
                    .child(free::alternatives(
                        planner,
                        original,
                        move || busy.get(),
                        move |slot| {
                            if let Some(time) = option_time(&slot) {
                                batch(|| {
                                    error.set(None);
                                    chosen.set(Some((slot, time)));
                                });
                            } else {
                                error.set(Some(CHANGED));
                            }
                        },
                    )),
            );
        let disabled = move || busy.get() || sender.get().is_none() || choosing();
        let plan = self.clone();
        let write = move || {
            if untracked(disabled) {
                return;
            }
            let Some(from) = sender
                .get_untracked()
                .filter(|index| plan.senders.contains(index))
                .and_then(|index| snapshot.senders.get(index))
                .cloned()
            else {
                return;
            };
            let Some((slot, time)) = chosen.get_untracked() else {
                return;
            };
            let event = Rc::clone(&event);
            let snapshot = Rc::clone(&snapshot);
            let to = plan.organizer.clone();
            let title = title.clone();
            error.set(None);
            busy.set(true);
            store.run_operation(async move {
                let ready = async {
                    let revision = store.calendar_revision();
                    if review(store, &event, false).await? != *snapshot || !owner.is_live() {
                        return Err(CHANGED);
                    }
                    if !slot.available(planner, original, owner).await? {
                        return Err(Message::Label("calendar.team.proposal.unavailable"));
                    }
                    if revision != store.calendar_revision()
                        || ui::now_seconds().is_none_or(|now| now >= original.start)
                        || option_time(&slot).as_deref() != Some(time.as_str())
                    {
                        return Err(CHANGED);
                    }
                    Ok(())
                }
                .await;
                if !owner.is_live() {
                    return;
                }
                busy.set(false);
                if let Err(issue) = ready {
                    error.set(Some(issue));
                    return;
                }
                let subject = nsh_core::t!("calendar.team.proposal.subject", title = title.clone());
                let text = nsh_core::t!(
                    "calendar.team.proposal.text",
                    title = title,
                    current = snapshot.time.clone(),
                    proposed = time
                );
                let text = time_note(text, slot.other_time().is_some());
                batch(|| {
                    planner.meeting_mail.set(None);
                    nav.open_work_draft(from, vec![to], subject, text, Vec::new());
                });
            });
        };
        view()
            .flex_1()
            .min_h(px(0.0))
            .child(scroll().flex_1().min_h(px(0.0)).child(content))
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
                        ui::button(Variant::Ghost, tr("calendar.team.proposal.back"))
                            .disabled(move || busy.get())
                            .on_press(move || opened.set(false)),
                    )
                    .child(
                        ui::button(Variant::Primary, tr("calendar.team.proposal.write"))
                            .disabled(disabled)
                            .busy(move || busy.get())
                            .on_press(write),
                    ),
            ))
    }
}
