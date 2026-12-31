//! A versioned personal decision log. A person must choose both the
//! outcome and the supporting mail. Opening a reply never changes status.
use super::{ButtonSize, Message, Panel, Variant, clean_invisible_text, tr, ui};
use fluxmail_proto::{
    MailTask, ReviewDecision, ReviewEdit, ReviewMail, ReviewPerson, ReviewRegister, ReviewVersion,
    TaskStep,
};
use nsh_core::{geometry::percentage, prelude::*};
use std::{collections::BTreeSet, rc::Rc};

#[derive(Clone, Copy, PartialEq)]
enum Page {
    List,
    Start,
    Record(usize),
}

#[derive(Clone, Copy)]
struct Ledger {
    panel: Panel,
    loaded: Resource<Rc<ReviewRegister>, Message>,
    page: Signal<Page>,
    busy: Signal<bool>,
    error: Signal<Option<Message>>,
}

fn decision(value: ReviewDecision) -> &'static str {
    match value {
        ReviewDecision::Pending => "office.decision.pending",
        ReviewDecision::Approved => "office.decision.approved",
        ReviewDecision::Revise => "office.decision.revise",
        ReviewDecision::Rejected => "office.decision.rejected",
    }
}

fn title(mail: &ReviewMail) -> String {
    let subject = clean_invisible_text(&mail.subject).replace(char::is_control, " ");
    let date = ui::message_date(mail.key.date).unwrap_or_default();
    format!("{date} · {subject}")
}

fn evidence(data: &ReviewRegister, person: &ReviewPerson) -> Option<ReviewMail> {
    let key = person.evidence.as_ref()?;
    data.sources
        .iter()
        .find(|mail| mail.sender == person.address && &mail.key == key)
        .cloned()
}

impl Ledger {
    fn back(self) {
        if !self.busy.get_untracked() {
            self.error.set(None);
            self.page.set(Page::List);
        }
    }

    fn save(self, data: Stored<Rc<ReviewRegister>>, change: ReviewEdit) {
        if self.busy.get_untracked() || !untracked(|| self.panel.state.matches_mailbox()) {
            return;
        }
        self.busy.set(true);
        self.error.set(None);
        let shown = data.with(|view| (**view).clone());
        spawn(async move {
            let saved = self.panel.store.save_mail_review(shown, change).await;
            if self.busy.try_get() != Some(true) {
                return;
            }
            self.busy.set(false);
            match saved {
                Ok(()) => {
                    self.page.set(Page::List);
                    self.loaded.refetch();
                }
                Err(error) => self.error.set(Some(error)),
            }
        });
    }

    fn open(self, mail: ReviewMail) {
        if self.busy.get_untracked() || !untracked(|| self.panel.state.matches_mailbox()) {
            return;
        }
        let id = self.panel.sent.get().id;
        self.busy.set(true);
        spawn(async move {
            let result = self.panel.store.review_register(id).await;
            if self.busy.try_get() != Some(true) || !self.panel.state.matches_mailbox() {
                return;
            }
            self.busy.set(false);
            if result.is_ok_and(|view| view.sources.contains(&mail)) {
                self.panel.state.current.set(None);
                self.panel
                    .nav
                    .open_message(Some(mail.mailbox), mail.message);
            } else {
                self.error.set(Some(super::CHANGED));
            }
        });
    }

    fn list(self, shown: Stored<Rc<ReviewRegister>>) -> AnyElement {
        let data = shown.get();
        let latest = data.versions.len().saturating_sub(1);
        let chosen = signal(latest);
        let empty = data.versions.is_empty();
        let blocked = data.complete
            || data.versions.len() >= ReviewVersion::MAX_VERSIONS
            || data.eligible.is_empty();
        let note = if data.complete {
            "office.decision.closed"
        } else if data.eligible.is_empty() {
            "office.decision.none"
        } else if data.versions.len() >= ReviewVersion::MAX_VERSIONS {
            "office.decision.limit"
        } else {
            "office.decision.hint"
        };
        let options = data
            .versions
            .iter()
            .enumerate()
            .rev()
            .map(|(i, version)| ui::option_label(i, ui::UiLabel::from(version.name.clone())))
            .collect();
        let selector = (!empty).then(|| {
            ui::form().row(ui::setting(tr("office.decision.version")).field(ui::select(
                "office.decision.version",
                options,
                move || chosen.get(),
                move |index| chosen.set(index),
            )))
        });
        let summary = move || {
            shown.with(|view| {
                let Some(version) = view.versions.get(chosen.get()) else {
                    return tr("office.decision.empty")();
                };
                let pending = version
                    .people
                    .iter()
                    .filter(|who| who.decision == ReviewDecision::Pending)
                    .count();
                nsh_core::t!(
                    if version.people.len() == 1 {
                        "office.decision.one"
                    } else {
                        "office.decision.summary"
                    },
                    version = &version.name,
                    count = version.people.len(),
                    pending = pending
                )
            })
        };
        let controls = ui::dialog_body()
            .gap_2()
            .child(ui::note(tr(note)))
            .child(selector)
            .child(ui::caption(summary))
            .child(when(
                move || chosen.get() != latest,
                || ui::note(tr("office.decision.history")),
            ));
        let rows = dynamic(move || {
            let index = chosen.get();
            let version = shown.with(|view| view.versions.get(index).cloned())?;
            let people = stored(version.people);
            let editable = index == latest && !data.complete;
            Some(
                nsh_core::element::list(
                    move || people.with(|rows| rows.len()),
                    move |at| {
                        dynamic(move || {
                            let position = at.index();
                            let who = people.with(|people| people.get(position).cloned())?;
                            Some(self.person(shown, who, position, editable))
                        })
                    },
                )
                .estimated_item_size(px(112.0))
                .flex_1()
                .min_h(px(0.0))
                .test_id("review-people")
                .into_element(),
            )
        });
        view()
            .flex_1()
            .min_h(px(0.0))
            .child(
                scroll()
                    .min_h(px(0.0))
                    .max_h(percentage(44.0))
                    .child(controls),
            )
            .child(rows)
            .child(ui::dialog_footer(
                view()
                    .flex_1()
                    .flex_row()
                    .flex_wrap()
                    .justify_end()
                    .gap_2()
                    .child(
                        ui::button(Variant::Outline, tr("office.replies.refresh"))
                            .disabled(move || self.busy.get())
                            .on_press(move || {
                                self.error.set(None);
                                self.loaded.refetch();
                            }),
                    )
                    .child(
                        ui::button(Variant::Primary, tr("office.decision.start"))
                            .disabled(move || blocked || self.busy.get())
                            .on_press(move || self.page.set(Page::Start)),
                    ),
            ))
            .into_element()
    }

    fn person(
        self,
        shown: Stored<Rc<ReviewRegister>>,
        who: ReviewPerson,
        position: usize,
        editable: bool,
    ) -> AnyElement {
        let source = shown.with(|view| evidence(view, &who));
        let address = who.address.clone();
        let status = decision(who.decision);
        let stamp = who.recorded_at.and_then(ui::message_date);
        let evidence_line = source.as_ref().map(title).or_else(|| {
            who.evidence
                .is_some()
                .then(|| tr("office.decision.missing")())
        });
        let allowed = editable && shown.with(|view| view.eligible.contains(&address));
        view()
            .px_5()
            .py_2()
            .gap_1()
            .child(ui::caption(who.address))
            .child(ui::note(move || {
                stamp
                    .as_ref()
                    .map_or_else(tr(status), |at| format!("{} · {at}", tr(status)()))
            }))
            .child(evidence_line.map(ui::note))
            .child(
                view()
                    .flex_row()
                    .flex_wrap()
                    .gap_2()
                    .child(allowed.then(|| {
                        ui::sized_button(
                            Variant::Outline,
                            ButtonSize::Sm,
                            tr("office.decision.record"),
                        )
                        .accessibility_label(move || {
                            Some(nsh_core::t!("office.decision.for", address = &address).into())
                        })
                        .disabled(move || self.busy.get())
                        .on_press(move || self.page.set(Page::Record(position)))
                    }))
                    .child(source.map(|mail| {
                        ui::sized_button(
                            Variant::Ghost,
                            ButtonSize::Sm,
                            tr("office.decision.open_mail"),
                        )
                        .disabled(move || self.busy.get())
                        .on_press(move || self.open(mail.clone()))
                    })),
            )
            .into_element()
    }

    fn start(self, shown: Stored<Rc<ReviewRegister>>) -> AnyElement {
        let name = signal(String::new());
        let selected = signal(BTreeSet::<String>::new());
        let valid = move || {
            name.with(|value| {
                let label = value.trim();
                TaskStep::has_visible_text(label)
                    && MailTask::valid_label(label)
                    && label.chars().count() <= ReviewVersion::MAX_NAME
                    && shown.with(|data| {
                        data.versions
                            .iter()
                            .all(|old| old.name.to_lowercase() != label.to_lowercase())
                    })
            })
        };
        let controls = ui::dialog_body()
            .gap_2()
            .child(ui::note(tr("office.decision.new_hint")))
            .child(ui::text_field("office.decision.name", name).disabled(move || self.busy.get()))
            .child(when(
                move || !valid() && !name.with(String::is_empty),
                || ui::inline_error(tr("office.decision.invalid")),
            ))
            .child(ui::caption(move || {
                nsh_core::t!(
                    "office.decision.people",
                    count = selected.with(BTreeSet::len),
                    limit = ReviewVersion::MAX_PEOPLE
                )
            }));
        let people = nsh_core::element::list(
            move || shown.with(|view| view.eligible.len()),
            move |at| {
                dynamic(move || {
                    let address = shown.with(|view| view.eligible.get(at.index()).cloned())?;
                    let key = stored(address.clone());
                    let marked =
                        move || selected.with(|set| key.with(|address| set.contains(address)));
                    Some(
                        view()
                            .px_5()
                            .py_2()
                            .flex_row()
                            .gap_2()
                            .items_center()
                            .child(
                                ui::selection_box(
                                    "review-person",
                                    move || {
                                        key.with(|address| {
                                            nsh_core::t!(
                                                "office.decision.include",
                                                address = address
                                            )
                                        })
                                    },
                                    marked,
                                    || false,
                                    move || {
                                        if self.busy.get_untracked() {
                                            return;
                                        }
                                        selected.update(|set| {
                                            let address = key.get();
                                            if !set.remove(&address)
                                                && set.len() < ReviewVersion::MAX_PEOPLE
                                            {
                                                set.insert(address);
                                            }
                                        });
                                    },
                                )
                                .disabled(move || {
                                    self.busy.get()
                                        || !marked()
                                            && selected.with(BTreeSet::len)
                                                >= ReviewVersion::MAX_PEOPLE
                                }),
                            )
                            .child(view().flex_1().min_w(px(0.0)).child(ui::caption(address))),
                    )
                })
            },
        )
        .estimated_item_size(px(54.0))
        .flex_1()
        .min_h(px(0.0));
        let write = move || {
            if !untracked(valid) || selected.with_untracked(BTreeSet::is_empty) {
                return;
            }
            self.save(
                shown,
                ReviewEdit::Start {
                    name: name.get_untracked().trim().to_owned(),
                    people: selected.get_untracked().into_iter().collect(),
                },
            );
        };
        view()
            .flex_1()
            .min_h(px(0.0))
            .child(
                scroll()
                    .min_h(px(0.0))
                    .max_h(percentage(52.0))
                    .keyboard_taps(KeyboardTaps::Handled)
                    .child(controls),
            )
            .child(people)
            .child(ui::dialog_footer(
                view()
                    .flex_1()
                    .flex_row()
                    .justify_end()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        ui::button(Variant::Outline, tr("common.cancel"))
                            .on_press(move || self.back()),
                    )
                    .child(
                        ui::button(Variant::Primary, tr("office.decision.create"))
                            .disabled(move || {
                                self.busy.get() || !valid() || selected.with(BTreeSet::is_empty)
                            })
                            .on_press(write),
                    ),
            ))
            .into_element()
    }

    fn record(self, shown: Stored<Rc<ReviewRegister>>, index: usize) -> Option<AnyElement> {
        let data = shown.get();
        let version = data.versions.last()?;
        let person = version.people.get(index)?;
        let address = person.address.clone();
        let identity = nsh_core::t!(
            "office.decision.current",
            name = &version.name,
            address = &address
        );
        let source = signal(None);
        let verdict = signal(ReviewDecision::Pending);
        let available = data.sources.iter().filter(|mail| {
            mail.sender == address
                && !data
                    .versions
                    .iter()
                    .rev()
                    .skip(1)
                    .flat_map(|old| old.people.iter())
                    .filter_map(|person| person.evidence.as_ref())
                    .any(|key| key.rfc_id == mail.key.rfc_id)
        });
        let options =
            std::iter::once(ui::option(None, "office.decision.choose"))
                .chain(available.map(|mail| {
                    ui::option_label(Some(mail.message), ui::UiLabel::from(title(mail)))
                }))
                .collect::<Vec<_>>();
        let missing = options.len() == 1;
        let display = move || {
            shown.with(|view| {
                view.sources
                    .iter()
                    .find(|item| Some(item.message) == source.get())
                    .cloned()
            })
        };
        let current = person.decision;
        let edit = ui::dialog_body()
            .gap_3()
            .child(ui::caption(identity))
            .child(ui::note(tr("office.decision.proof")))
            .child((current != ReviewDecision::Pending).then(|| {
                ui::caution(move || {
                    nsh_core::t!("office.decision.replace", status = tr(decision(current))())
                })
            }))
            .child(missing.then(|| ui::caution(tr("office.decision.unavailable"))))
            .child(
                ui::form().row(ui::setting(tr("office.decision.basis")).field(ui::select(
                    "office.decision.basis",
                    options,
                    move || source.get(),
                    move |item| {
                        if !self.busy.get_untracked() {
                            source.set(item);
                        }
                    },
                ))),
            )
            .child(dynamic(move || {
                let mail = display()?;
                Some(
                    view().gap_2().child(ui::note(title(&mail))).child(
                        ui::button(Variant::Outline, tr("office.decision.open_mail"))
                            .on_press(move || self.open(mail.clone())),
                    ),
                )
            }))
            .child(
                ui::choice(
                    "office.decision.verdict",
                    [
                        ReviewDecision::Approved,
                        ReviewDecision::Revise,
                        ReviewDecision::Rejected,
                    ]
                    .map(|value| ui::option(value, decision(value)))
                    .into(),
                    move || verdict.get(),
                    move |value| verdict.set(value),
                )
                .disabled(move || self.busy.get()),
            );
        let save = move || {
            if let Some(source) = source.get_untracked()
                && verdict.get_untracked() != ReviewDecision::Pending
            {
                self.save(
                    shown,
                    ReviewEdit::Record {
                        address: address.clone(),
                        decision: verdict.get_untracked(),
                        source,
                    },
                );
            }
        };
        Some(
            view()
                .flex_1()
                .min_h(px(0.0))
                .child(scroll().flex_1().min_h(px(0.0)).child(edit))
                .child(ui::dialog_footer(
                    view()
                        .flex_1()
                        .flex_row()
                        .flex_wrap()
                        .justify_end()
                        .gap_2()
                        .child(
                            ui::button(Variant::Outline, tr("common.cancel"))
                                .on_press(move || self.back()),
                        )
                        .child(
                            ui::button(Variant::Primary, tr("office.decision.save"))
                                .disabled(move || {
                                    self.busy.get()
                                        || source.get().is_none()
                                        || verdict.get() == ReviewDecision::Pending
                                })
                                .on_press(save),
                        ),
                ))
                .into_element(),
        )
    }
}

pub(super) fn dialog(panel: Panel, close: impl Fn() + Copy + 'static) -> AnyElement {
    let loaded = resource(
        || Some(()),
        move |(), _| {
            let sent = panel.sent.get();
            async move {
                let register = panel.store.review_register(sent.id).await?;
                if sent.account != register.account {
                    return Err(super::CHANGED);
                }
                Ok(Rc::new(register))
            }
        },
    );
    let ledger = Ledger {
        panel,
        loaded,
        page: signal(Page::List),
        busy: signal(false),
        error: signal(None),
    };
    let cancel = move || {
        if ledger.busy.get_untracked() {
            return;
        }
        if ledger.page.get_untracked() == Page::List {
            close();
        } else {
            ledger.back();
        }
    };
    let title = move || {
        tr(match ledger.page.get() {
            Page::List => "office.decision.title",
            Page::Start => "office.decision.start",
            Page::Record(_) => "office.decision.record",
        })()
    };
    let body = view()
        .test_id("review-register")
        .min_h(px(0.0))
        .style_when(ui::is_compact, |s| s.flex_1())
        .style_when(
            || !ui::is_compact(),
            |s| s.h(move || px((window().height.0 - 48.0).clamp(0.0, 620.0))),
        )
        .child(ui::dialog_header(title, cancel))
        .child(dynamic(move || {
            ledger.error.get().map(|err| {
                view()
                    .px_5()
                    .child(ui::inline_error(err.text()))
                    .into_element()
            })
        }))
        .child(dynamic(move || {
            if loaded.loading() {
                return Some(ui::loading_banner("mail.loading").into_element());
            }
            if let Some(error) = loaded.error() {
                return Some(
                    ui::dialog_body()
                        .child(ui::inline_error(error.text()))
                        .into_element(),
                );
            }
            let data = stored(loaded.get()?);
            let page = ledger.page.get();
            untracked(move || match page {
                Page::List => Some(ledger.list(data)),
                Page::Start => Some(ledger.start(data)),
                Page::Record(i) => ledger.record(data, i),
            })
        }));
    ui::modal(title, px(560.0), ui::ModalPlacement::Adaptive, cancel, body).into_element()
}
