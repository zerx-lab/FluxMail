//! Review one project's current local follow-ups for an explicit calendar
//! week. This is independent of the page selection and saved list views.

mod output;
mod report;

use fluxmail_proto::{AccountId, TaskLabelField};
use nsh_core::prelude::*;

use self::report::{CHANGED, Report, Week};
use super::Center;
use crate::{
    i18n::tr,
    pages::records::team,
    store::{Message, task_views::MailboxKey},
    ui::{self, ButtonSize, Icon, Variant},
};

pub(super) fn button(state: Center) -> impl IntoElement {
    dynamic(move || {
        let label = tr("organizer.team.progress");
        let button = if ui::is_cramped() {
            ui::sized_icon_button(ButtonSize::Md, Icon::Table, label)
        } else {
            ui::sized_button(Variant::Outline, ButtonSize::Sm, label)
        };
        button
            .disabled(state.busy)
            .on_press(move || state.progress_open.set(true))
    })
}

pub(super) fn dialog(state: Center) -> impl IntoElement {
    when(state.progress_open, move || form(state))
}

#[derive(Clone, Copy)]
struct Form {
    state: Center,
    account: Signal<Option<(AccountId, MailboxKey)>>,
    project: Signal<String>,
    person: Signal<String>,
    previous: Signal<bool>,
    error: Signal<Option<Message>>,
    request: Signal<Option<Report>>,
    busy: Signal<bool>,
}

impl Form {
    fn back(self) {
        if !self.busy.get_untracked() {
            self.request.set(None);
        }
    }

    fn week(self) -> Option<Week> {
        let zone = ui::local_zone();
        let day = ui::now(zone.clone())?.date();
        Week::from(day, self.previous.get(), zone)
    }

    fn review(self) -> Result<Report, Message> {
        let (account, key) = self.account.get_untracked().ok_or(CHANGED)?;
        let project = team::read(self.project)?;
        let person = team::read(self.person)?;
        let week = self.week().ok_or(CHANGED)?;
        if project.is_empty() || self.state.store.task_scope(account).as_ref() != Some(&key) {
            return Err(CHANGED);
        }
        Ok(Report {
            account,
            key,
            project,
            person: (!person.is_empty()).then_some(person),
            week,
        })
    }

    fn fields(self) -> impl IntoElement {
        let store = self.state.store;
        // A list filtered by action owner is not what the report counts.
        let hint = if self
            .state
            .team
            .with_untracked(|values| values.owner.is_some())
        {
            "organizer.team.progress_owner_hint"
        } else {
            "organizer.team.progress_dates"
        };
        let id = move || self.account.with(|value| value.as_ref().map(|(id, _)| *id));
        let select = move |account| {
            if id() == Some(account) {
                return;
            }
            batch(|| {
                self.project.set(String::new());
                self.person.set(String::new());
                self.error.set(None);
                self.account
                    .set(store.task_scope(account).map(|key| (account, key)));
            });
        };
        let week = computed(move || {
            // Keep the visible dates current if the machine wakes in a new
            // week. An already reviewed report keeps its explicit dates.
            let _tick = self.state.now.get();
            self.week()
        });
        view()
            .flex_shrink(1.0)
            .min_h(px(0.0))
            .style_when(ui::is_compact, |s| s.flex_1())
            .child(
                scroll()
                    .flex_shrink(1.0)
                    .min_h(px(0.0))
                    .style_when(ui::is_compact, |s| s.flex_1())
                    .keyboard_taps(KeyboardTaps::Handled)
                    .child(
                        ui::dialog_body()
                            .gap_3()
                            .child(ui::note(tr(hint)))
                            .child(
                                view().items_start().child(
                                    ui::menu(
                                        ui::menu_button(
                                            ButtonSize::Md,
                                            move || {
                                                id().map_or_else(
                                                    || nsh_core::t!("organizer.team.account"),
                                                    |id| store.folder_account_address(id),
                                                )
                                            },
                                            tr("organizer.team.account"),
                                        ),
                                        false,
                                    )
                                    .children(
                                        store.accounts().into_iter().map(move |entry| {
                                            let account = entry.id;
                                            ui::check_menu_item(
                                                move || entry.address.to_string(),
                                                move || id() == Some(account),
                                                move || select(account),
                                            )
                                        }),
                                    ),
                                ),
                            )
                            .child(dynamic(move || {
                                let account = id()?;
                                Some(untracked(|| {
                                    view()
                                        .gap_2()
                                        .child(team::required_project(store, account, self.project))
                                        .child(team::field(
                                            store,
                                            account,
                                            TaskLabelField::Person,
                                            self.person,
                                            || false,
                                        ))
                                        .child(ui::note(tr("organizer.team.progress_team")))
                                        .into_element()
                                }))
                            }))
                            .child(ui::choice(
                                "organizer.team.progress_week",
                                vec![
                                    ui::option(false, "mail.date.this_week"),
                                    ui::option(true, "mail.date.last_week"),
                                ],
                                move || self.previous.get(),
                                move |last| self.previous.set(last),
                            ))
                            .child(ui::caption(move || {
                                week.with(|w| w.as_ref().map(Week::label).unwrap_or_default())
                            }))
                            .child(dynamic(move || {
                                self.error
                                    .get()
                                    .map(|problem| ui::inline_error(problem.text()))
                            })),
                    ),
            )
            .child(ui::dialog_footer(
                view()
                    .flex_1()
                    .flex_row()
                    .flex_wrap()
                    .justify_end()
                    .gap_2()
                    .child(
                        ui::button(Variant::Outline, tr("common.cancel"))
                            .on_press(move || self.state.progress_open.set(false)),
                    )
                    .child(
                        ui::button(Variant::Primary, tr("organizer.team.progress_review"))
                            .disabled(move || {
                                id().is_none() || self.project.with(|s| s.trim().is_empty())
                            })
                            .on_press(move || match self.review() {
                                Ok(report)
                                    if week.get_untracked().as_ref() == Some(&report.week) =>
                                {
                                    self.error.set(None);
                                    self.request.set(Some(report));
                                }
                                Ok(_) => {
                                    self.state.refresh();
                                    self.error.set(Some(CHANGED));
                                }
                                Err(error) => self.error.set(Some(error)),
                            }),
                    ),
            ))
    }
}

fn form(state: Center) -> impl IntoElement {
    let store = state.store;
    // This dialog also reaches the sync notice on short desktop windows.
    // Keep its actions reachable and restore the notice when it closes.
    store.notifications().defer_sync();
    let selected = state
        .account
        .get_untracked()
        .or_else(|| match store.account_ids().as_slice() {
            [id] => Some(*id),
            _ => None,
        });
    let labels = state.team.get_untracked();
    let form = Form {
        state,
        account: signal(selected.and_then(|id| store.task_scope(id).map(|key| (id, key)))),
        project: signal(labels.project.unwrap_or_default()),
        person: signal(labels.person.unwrap_or_default()),
        previous: signal(false),
        error: signal(None),
        request: signal(None),
        busy: signal(false),
    };
    effect(move || {
        if form.account.with(|selected| {
            selected
                .as_ref()
                .is_some_and(|(id, key)| store.task_scope(*id).as_ref() != Some(key))
        }) {
            state.progress_open.set(false);
            state.issue.set(Some(CHANGED));
        }
    });
    let close = move || {
        if form.request.with_untracked(Option::is_some) {
            form.back();
        } else {
            state.progress_open.set(false);
        }
    };
    let title = tr("organizer.team.progress");
    let content = view()
        .min_h(px(0.0))
        .style_when(ui::is_compact, |s| s.flex_1())
        .style_when(
            || !ui::is_compact(),
            |s| s.max_h(move || px((window().height.0 - 48.0).clamp(0.0, 684.0))),
        )
        // The report's preview scrolls in a fixed height; the form is as
        // tall as its fields.
        .style_when(
            move || !ui::is_compact() && form.request.with(Option::is_some),
            |s| s.h(move || px((window().height.0 - 48.0).clamp(0.0, 684.0))),
        )
        .child(ui::dialog_title_when_with_disabled_close(
            title,
            // The report's footer goes back to the form; it has no way out.
            move || form.busy.get() || form.request.with(Option::is_none),
            move || form.busy.get(),
            close,
        ))
        .child(dynamic(move || match form.request.get() {
            None => untracked(|| form.fields().into_element()),
            Some(request) => untracked(|| output::review(form, request).into_element()),
        }));
    ui::modal(
        title,
        px(580.0),
        ui::ModalPlacement::Adaptive,
        close,
        content,
    )
}
