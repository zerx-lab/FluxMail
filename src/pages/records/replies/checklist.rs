//! A selection on a sent envelope becomes a draft of local actions.
//! Nothing is sent. Delivery and reply status are not decisions.

use std::{collections::BTreeSet, rc::Rc};

use fluxmail_proto::{MailTask, MessageRecord, MessageSummary, TaskStatus, TaskStep};
use nsh_core::prelude::*;

use super::{Editor, Panel, Person, Review, model};
use crate::{
    i18n::tr,
    pages::records::{Kind, Request},
    recipient::mailbox_key,
    store::{ComposeSender, Message, Store},
    ui::{self, Variant},
};

const CHANGED: Message = Message::Label("office.replies.checklist.changed");

#[derive(PartialEq)]
pub(in crate::pages::records) struct Prepared {
    sent: Rc<MessageSummary>,
    sender: ComposeSender,
    recipients: Vec<(String, bool)>,
    pub(in crate::pages::records) before: MessageRecord,
    pub(in crate::pages::records) steps: Vec<TaskStep>,
}

impl Prepared {
    /// A new reply is harmless. A different sender or an address that no
    /// longer belongs to the reviewed visible recipients requires a review.
    pub(in crate::pages::records) async fn verify(&self, store: Store) -> Result<(), Message> {
        let current = model::load(store, self.sent.clone())
            .await
            .map_err(|error| {
                if error == model::CHANGED {
                    CHANGED
                } else {
                    error
                }
            })?;
        if !store.sender_current(&self.sender)
            || current.sender.as_ref() != Some(&self.sender)
            || !self.recipients.iter().all(|(address, cc)| {
                current
                    .people
                    .iter()
                    .any(|person| person.carbon == *cc && person.address == *address)
            })
        {
            return Err(CHANGED);
        }
        Ok(())
    }
}

fn existing(record: &MessageRecord) -> &[TaskStep] {
    record
        .task
        .as_ref()
        .map_or(&[], |task| task.steps.as_slice())
}

fn available(record: &MessageRecord) -> usize {
    MailTask::MAX_STEPS.saturating_sub(existing(record).len())
}

fn completed(record: &MessageRecord) -> bool {
    record
        .task
        .as_ref()
        .is_some_and(|task| task.status == TaskStatus::Done)
}

fn duplicate(record: &MessageRecord, title: &str, address: &str) -> bool {
    let key = mailbox_key(address);
    existing(record).iter().any(|step| {
        step.title == title.trim()
            && (step.person == address || (key.is_some() && mailbox_key(&step.person) == key))
    })
}

/// Deselecting Cc also removes Cc addresses hidden by the search term.
fn exclude_cc(people: &[Person], selected: &mut BTreeSet<usize>) {
    selected.retain(|index| people.get(*index).is_some_and(|person| !person.carbon));
}

fn actions(
    record: &MessageRecord,
    people: &[Person],
    selected: &BTreeSet<usize>,
    cc: bool,
    title: &str,
) -> Result<Vec<TaskStep>, String> {
    if completed(record) {
        return Err(tr("office.replies.checklist.done")());
    }
    if selected.len() > available(record) {
        return Err(nsh_core::t!(
            "office.action.limit",
            count = MailTask::MAX_STEPS
        ));
    }
    let title = title.trim();
    let mut steps = Vec::with_capacity(selected.len());
    let mut seen = BTreeSet::new();
    for index in selected {
        let Some(person) = people.get(*index).filter(|person| cc || !person.carbon) else {
            return Err(CHANGED.text());
        };
        let key = mailbox_key(&person.address).ok_or_else(|| CHANGED.text())?;
        if !seen.insert(key) || duplicate(record, title, &person.address) {
            return Err(tr("office.replies.checklist.duplicate")());
        }
        if !MailTask::valid_label(&person.address) {
            return Err(tr("office.replies.checklist.invalid")());
        }
        let step = TaskStep {
            title: title.to_owned(),
            person: person.address.clone(),
            done: false,
            ..Default::default()
        };
        if !step.is_valid() {
            return Err(nsh_core::t!(
                "office.action.invalid",
                limit = TaskStep::MAX_TITLE
            ));
        }
        steps.push(step);
    }
    Ok(steps)
}

#[derive(Clone, Copy)]
struct Picker {
    panel: Panel,
    review: Stored<Rc<Review>>,
    record: Stored<Rc<MessageRecord>>,
    cc: Signal<bool>,
    selected: Signal<BTreeSet<usize>>,
    title: Signal<String>,
    term: Signal<String>,
    checking: Signal<bool>,
    error: Signal<Option<Message>>,
}

impl Picker {
    fn plan(self) -> Result<Vec<TaskStep>, String> {
        self.selected.with(|selected| {
            self.title.with(|title| {
                actions(
                    &self.record.get(),
                    &self.review.get().people,
                    selected,
                    self.cc.get(),
                    title,
                )
            })
        })
    }

    fn blocked(self) -> bool {
        self.checking.get() || self.error.with(Option::is_some)
    }

    fn apply(self) {
        if untracked(|| self.blocked()) {
            return;
        }
        let Ok(steps) = untracked(|| self.plan()) else {
            return;
        };
        if steps.is_empty() {
            return;
        }
        let panel = self.panel;
        let review = self.review.get();
        let Some(sender) = review.sender.clone() else {
            return;
        };
        let sent = panel.sent.get();
        let recipients = self.selected.with_untracked(|indices| {
            indices
                .iter()
                .filter_map(|at| review.people.get(*at))
                .map(|person| (person.address.clone(), person.carbon))
                .collect()
        });
        let prepared = Rc::new(Prepared {
            sent: Rc::clone(&sent),
            sender,
            recipients,
            steps,
            before: (*self.record.get()).clone(),
        });
        self.checking.set(true);
        panel.store.run_operation(async move {
            let result = async {
                prepared.verify(panel.store).await?;
                if panel.store.message_record(sent.id).await? != prepared.before {
                    return Err(Message::Label("organizer.conflict"));
                }
                Ok(())
            }.await;
            if self.checking.try_get() != Some(true)
                || !panel.state.matches_mailbox()
                || !panel.state.current.with_untracked(|editor| {
                    matches!(editor, Some((_, Editor::Replies(active))) if Rc::ptr_eq(active, &sent))
                }) {
                return;
            }
            self.checking.set(false);
            if let Err(error) = result {
                self.error.set(Some(error));
                return;
            }
            panel.state.show(Editor::Single(Request {
                message: sent.id,
                mailbox: sent.mailbox,
                account: sent.account,
                subject: sent.subject.clone(),
                kind: Kind::Task,
                checklist: Some(prepared),
                source: None,
            }));
        });
    }

    fn row(self, index: usize) -> Option<AnyElement> {
        let person = self.review.get().people.get(index)?.clone();
        let valid = MailTask::valid_label(&person.address);
        let role = if person.carbon {
            "compose.cc"
        } else {
            "compose.to"
        };
        let address = person.address;
        let for_key = address.clone();
        let repeated = move || {
            self.title
                .with(|title| duplicate(&self.record.get(), title, &for_key))
        };
        let selected = move || self.selected.with(|set| set.contains(&index));
        let left = available(&self.record.get());
        let disabled = {
            let repeated = repeated.clone();
            move || {
                self.blocked()
                    || !valid
                    || (!selected() && (self.selected.with(BTreeSet::len) >= left || repeated()))
            }
        };
        let locked = disabled.clone();
        Some(
            ui::composer::recipient_check_row(
                move || address.clone(),
                move || {
                    tr(if !valid {
                        "office.replies.checklist.invalid"
                    } else if repeated() {
                        "office.replies.checklist.already"
                    } else {
                        role
                    })()
                },
                selected,
                disabled,
                move || {
                    if !untracked(&locked) {
                        self.selected.update(|set| {
                            if !set.remove(&index) {
                                set.insert(index);
                            }
                        });
                    }
                },
            )
            .into_element(),
        )
    }

    fn rows(self) -> impl IntoElement {
        let indices = computed(move || {
            let cc = self.cc.get();
            let text = self.term.with(|term| term.trim().to_lowercase());
            self.review.with(|review| {
                review
                    .people
                    .iter()
                    .enumerate()
                    .filter(|(_, person)| {
                        (cc || !person.carbon)
                            && (text.is_empty() || person.address.to_lowercase().contains(&text))
                    })
                    .map(|(index, _)| index)
                    .collect::<Vec<_>>()
            })
        });
        let handle = element_ref();
        effect(move || {
            if !indices.with(Vec::is_empty) {
                handle.scroll_to_index(0, percentage(0.0), px(0.0), false);
            }
        });
        view()
            .flex_1()
            .min_h(px(0.0))
            .child(when(
                move || indices.with(Vec::is_empty),
                || ui::note(tr("office.replies.none")),
            ))
            .child(
                nsh_core::element::list(
                    move || indices.with(Vec::len),
                    move |at| {
                        dynamic(move || {
                            let index = indices.with(|rows| rows.get(at.index()).copied())?;
                            self.row(index)
                        })
                    },
                )
                .keys(move || indices.get())
                .element_ref(&handle)
                .test_id("review-action-people")
                .estimated_item_size(px(56.0))
                .keyboard_taps(KeyboardTaps::Handled)
                .flex_1()
                .min_h(px(0.0)),
            )
    }

    fn body(self, close: impl Fn() + Copy + 'static) -> AnyElement {
        let left = available(&self.record.get());
        let plan = computed(move || self.plan());
        let include_cc = self
            .review
            .with(|review| review.people.iter().any(|person| person.carbon));
        let options = ui::dialog_body()
            .gap_2()
            .child(ui::note(tr("office.replies.checklist.hint")))
            .child(
                ui::text_field("office.replies.checklist.action", self.title)
                    .disabled(move || self.blocked()),
            )
            .child(include_cc.then(|| {
                ui::switch_row(
                    "office.replies.checklist.cc",
                    None,
                    move || self.cc.get(),
                    move |value| {
                        if untracked(|| self.blocked()) {
                            return;
                        }
                        batch(|| {
                            self.cc.set(value);
                            if !value {
                                self.selected
                                    .update(|set| exclude_cc(&self.review.get().people, set));
                            }
                        });
                    },
                )
                .disabled(move || self.blocked())
            }));
        let count = move || self.selected.with(BTreeSet::len);
        view()
            .flex_1()
            .min_h(px(0.0))
            .child(
                scroll()
                    .min_h(px(0.0))
                    .max_h(percentage(39.0))
                    .child(options),
            )
            .child(
                ui::dialog_body()
                    .gap_2()
                    .flex_1()
                    .min_h(px(0.0))
                    .child(ui::search_field(
                        "office.replies.search",
                        self.term,
                        move || self.term.with(|value| !value.is_empty()),
                        || {},
                        move || self.term.set(String::new()),
                    ))
                    .child(ui::caption(move || {
                        nsh_core::t!(
                            "office.replies.checklist.capacity",
                            count = count(),
                            left = left
                        )
                    }))
                    .child(self.rows())
                    .child(dynamic(move || {
                        let problem = self
                            .error
                            .get()
                            .map(|issue| issue.text())
                            .or_else(|| plan.get().err())?;
                        Some(ui::inline_error(problem))
                    })),
            )
            .child(ui::dialog_footer(
                view()
                    .flex_1()
                    .flex_row()
                    .justify_end()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        ui::button(Variant::Outline, tr("common.cancel"))
                            .disabled(self.checking)
                            .on_press(close),
                    )
                    .child(
                        ui::button(Variant::Primary, move || {
                            nsh_core::t!("office.replies.checklist.apply", count = count())
                        })
                        .disabled(move || {
                            self.blocked() || count() == 0 || plan.with(Result::is_err)
                        })
                        .on_press(move || self.apply()),
                    ),
            ))
            .into_element()
    }
}

pub(super) fn dialog(
    panel: Panel,
    review: Rc<Review>,
    close: impl Fn() + Copy + 'static,
) -> AnyElement {
    let loaded = resource(
        || Some(()),
        move |(), _| async move {
            panel
                .store
                .message_record(panel.sent.get().id)
                .await
                .map(Rc::new)
        },
    );
    let review = stored(review);
    let checking = signal(false);
    let close = move || {
        if !checking.get_untracked() {
            close();
        }
    };
    let title = tr("office.replies.checklist.title");
    let content = view()
        .test_id("reply-checklist")
        .min_h(px(0.0))
        .style_when(ui::is_compact, |v| v.flex_1())
        .style_when(
            || !ui::is_compact(),
            |v| v.h(move || px((window().height.0 - 48.0).clamp(0.0, 660.0))),
        )
        .child(ui::dialog_title_when_with_disabled_close(
            title,
            // Cancel comes with the record.
            move || {
                checking.get()
                    || (!loaded.loading() && loaded.error().is_none() && loaded.get().is_some())
            },
            move || checking.get(),
            close,
        ))
        .child(dynamic(move || {
            if loaded.loading() {
                return Some(ui::loading_banner("mail.loading").into_element());
            }
            if let Some(error) = loaded.error() {
                return Some(
                    ui::dialog_body()
                        .gap_2()
                        .child(ui::inline_error(error.text()))
                        .child(
                            ui::button(Variant::Outline, tr("common.retry"))
                                .on_press(move || loaded.refetch()),
                        )
                        .into_element(),
                );
            }
            let record = loaded.get()?;
            if completed(&record) || available(&record) == 0 {
                let problem = if completed(&record) {
                    tr("office.replies.checklist.done")()
                } else {
                    nsh_core::t!(
                        "office.replies.checklist.limit",
                        limit = MailTask::MAX_STEPS
                    )
                };
                return Some(
                    ui::dialog_body()
                        .gap_2()
                        .child(ui::caution(problem))
                        .child(ui::button(Variant::Outline, tr("common.cancel")).on_press(close))
                        .into_element(),
                );
            }
            Some(untracked(move || {
                Picker {
                    panel,
                    review,
                    record: stored(record),
                    cc: signal(false),
                    selected: signal(BTreeSet::new()),
                    title: signal(tr("office.replies.checklist.default")()),
                    term: signal(String::new()),
                    checking,
                    error: signal(None),
                }
                .body(close)
            }))
        }));
    ui::modal(
        title,
        px(560.0),
        ui::ModalPlacement::Adaptive,
        close,
        content,
    )
    .into_element()
}
