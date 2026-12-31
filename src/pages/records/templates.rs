//! Offer a saved supplier or project checklist without running a mail rule.
//! A preview only adds to the enclosing draft, never to a live message.

mod manage;

use super::{
    Fields, MailTask, MailboxKey, Message, MessageSummary, Records, Store, TaskStatus, Variant, tr,
    ui,
};
use crate::{
    mail_security::clean_invisible_text,
    recipient::mailbox_key,
    store::task_templates::{CHANGED, LIMIT, Template},
    ui::ButtonSize,
};
use fluxmail_proto::{AccountId, JunkState, MailboxId, MailboxRole, MessageId};
use nsh_core::prelude::*;
use std::rc::Rc;

#[derive(Clone, PartialEq)]
pub(super) struct Source {
    account: AccountId,
    mailbox: MailboxId,
    id: MessageId,
    date: i64,
    sender: String,
    subject: String,
}

impl Source {
    pub(super) fn of(store: Store, mail: &MessageSummary) -> Option<Rc<Self>> {
        let folder = store.managed_folder(mail.mailbox)?;
        if folder.account != mail.account
            || !folder.selectable
            || matches!(
                folder.role,
                MailboxRole::Drafts
                    | MailboxRole::Sent
                    | MailboxRole::Junk
                    | MailboxRole::Trash
                    | MailboxRole::Scheduled
                    | MailboxRole::Memos
            )
            || mail.flags.draft
            || mail.phishing()
            || mail.junk_state() == JunkState::Junk
        {
            return None;
        }
        let from = mail.from.as_ref()?.address.trim();
        mailbox_key(from)?;
        Some(Rc::new(Self {
            account: mail.account,
            mailbox: mail.mailbox,
            id: mail.id,
            date: mail.date,
            sender: from.to_owned(),
            subject: mail.subject.clone(),
        }))
    }

    fn matches(&self, item: &Template) -> bool {
        item.matches(&self.sender, &self.subject)
    }

    pub(super) async fn verify(&self, store: Store) -> Result<(), Message> {
        let current = store.message_summary(self.id).await?;
        if Self::of(store, &current).as_deref() != Some(self) {
            return Err(Message::Label(CHANGED));
        }
        Ok(())
    }
}

#[derive(Clone, PartialEq)]
enum Page {
    Browse,
    Manage(Option<Rc<Template>>),
    Preview(Rc<Template>),
}

#[derive(Clone, Copy)]
struct Panel {
    state: Records,
    fields: Fields,
    scope: Stored<MailboxKey>,
    source: Stored<Rc<Source>>,
    applied: Signal<bool>,
    page: Signal<Page>,
    shown: Signal<bool>,
    locked: Signal<bool>,
    error: Signal<Option<Message>>,
}

impl Panel {
    fn go(self, page: Page) {
        if self.locked.get_untracked() {
            return;
        }
        self.error.set(None);
        self.page.set(page);
    }

    fn close(self) {
        if self.locked.get_untracked() {
            return;
        }
        if self.page.get_untracked() == Page::Browse {
            self.shown.set(false);
        } else {
            self.go(Page::Browse);
        }
    }

    fn show_error(self, key: &'static str) {
        self.error.set(Some(Message::Label(key)));
    }

    fn current(self) -> bool {
        self.shown.try_get() == Some(true) && self.state.matches_mailbox()
    }

    fn list(self) -> AnyElement {
        let source = self.source.get();
        let mut items = self.state.store.task_templates(&self.scope.get());
        items.sort_by_key(|item| !source.matches(item));
        let full = items.len() >= LIMIT;
        let chosen = signal(0usize);
        let options = items
            .iter()
            .enumerate()
            .map(|(index, item)| ui::option_label(index, ui::UiLabel::from(item.name.clone())))
            .collect();
        let all = stored(items);
        let sender = clean_invisible_text(&source.sender);
        let subject = clean_invisible_text(&source.subject).replace(char::is_control, " ");
        let heading = ui::dialog_body()
            .gap_3()
            .child(ui::note(nsh_core::t!(
                "office.pattern.source",
                from = sender,
                subject = subject
            )))
            .child(ui::note(tr("office.pattern.conditions")))
            .child(
                all.with(|items| items.is_empty())
                    .then(|| ui::note(tr("office.pattern.empty"))),
            )
            .child((!all.with(|items| items.is_empty())).then(|| {
                ui::form().row(ui::setting(tr("office.pattern.select")).field(ui::select(
                    "office.pattern.select",
                    options,
                    move || chosen.get(),
                    move |index| {
                        if !self.locked.get_untracked() {
                            self.error.set(None);
                            chosen.set(index);
                        }
                    },
                )))
            }))
            .child(dynamic(move || {
                let item = stored(all.with(|items| items.get(chosen.get()).cloned())?);
                let template = item.get();
                let matches = source.matches(&template);
                let info = view()
                    .gap_2()
                    .child((!template.sender.is_empty()).then(|| {
                        ui::note(nsh_core::t!(
                            "office.pattern.sender_line",
                            sender = template.sender
                        ))
                    }))
                    .child((!template.phrase.is_empty()).then(|| {
                        ui::note(nsh_core::t!(
                            "office.pattern.phrase_line",
                            phrase = template.phrase
                        ))
                    }))
                    .child((!template.project.is_empty()).then(|| {
                        ui::note(nsh_core::t!(
                            "organizer.team.project_line",
                            project = template.project
                        ))
                    }))
                    .child(ui::note(nsh_core::t!(
                        "office.pattern.count",
                        count = template.actions.len()
                    )))
                    .child(if matches {
                        ui::note(tr("office.pattern.match")).into_element()
                    } else {
                        ui::caution(tr("office.pattern.no_match")).into_element()
                    })
                    .child(
                        view()
                            .flex_row()
                            .flex_wrap()
                            .gap_2()
                            .child(
                                ui::sized_button(
                                    Variant::Outline,
                                    ButtonSize::Sm,
                                    tr("office.pattern.edit"),
                                )
                                .disabled(self.locked)
                                .on_press(move || self.go(Page::Manage(Some(Rc::new(item.get()))))),
                            )
                            .child(
                                ui::sized_button(
                                    Variant::Ghost,
                                    ButtonSize::Sm,
                                    tr("office.pattern.delete"),
                                )
                                .disabled(self.locked)
                                .on_press(move || self.delete(item)),
                            ),
                    );
                Some(info)
            }))
            .child(full.then(|| ui::caution(tr("office.pattern.limit"))))
            .child(when(
                move || self.fields.steps.with(|items| items.is_empty()),
                || ui::note(tr("office.pattern.need_actions")),
            ))
            .child(
                ui::button(Variant::Outline, tr("office.pattern.new"))
                    .disabled(move || {
                        full || self.locked.get()
                            || self.fields.steps.with(|items| items.is_empty())
                    })
                    .on_press(move || self.go(Page::Manage(None))),
            );
        let selected = move || all.with(|items| items.get(chosen.get()).cloned());
        let enabled = move || selected().is_some_and(|item| self.source.get().matches(&item));
        view()
            .flex_1()
            .min_h(px(0.0))
            .child(scroll().flex_1().min_h(px(0.0)).child(heading))
            .child(ui::dialog_footer(
                view()
                    .flex_1()
                    .flex_row()
                    .flex_wrap()
                    .gap_2()
                    .justify_end()
                    .child(
                        ui::button(Variant::Outline, tr("common.close"))
                            .test_id("templates-close")
                            .disabled(self.locked)
                            .on_press(move || self.close()),
                    )
                    .child(
                        ui::button(Variant::Primary, tr("office.pattern.preview"))
                            .disabled(move || self.locked.get() || !enabled())
                            .on_press(move || {
                                if let Some(item) = untracked(selected)
                                    && self.source.get().matches(&item)
                                {
                                    self.go(Page::Preview(Rc::new(item)));
                                }
                            }),
                    ),
            ))
            .into_element()
    }

    fn apply(self, item: Rc<Template>) {
        if self.locked.get_untracked() || !self.current() {
            return;
        }
        self.locked.set(true);
        self.error.set(None);
        let source = self.source.get();
        let store = self.state.store;
        spawn(async move {
            let result = source.verify(store).await;
            if !self.current() {
                return;
            }
            self.locked.set(false);
            if let Err(error) = result {
                self.error.set(Some(error));
                return;
            }
            if !source.matches(&item)
                || !store.template_unchanged(&self.scope.get(), &item)
                || self.fields.task.get_untracked() == TaskStatus::Done
            {
                self.show_error(CHANGED);
                return;
            }
            let fields = self.fields;
            let existing = fields.steps.get_untracked();
            let plan = item.preview(&fields.project.get_untracked(), &existing);
            if plan.additions.len() + existing.len() > MailTask::MAX_STEPS {
                self.show_error("office.pattern.capacity");
                return;
            }
            if plan.additions.is_empty() && plan.project.is_none() {
                self.show_error("office.pattern.nothing");
                return;
            }
            batch(|| {
                if let Some(project) = plan.project {
                    fields.project.set(project);
                }
                fields.steps.update(|steps| steps.extend(plan.additions));
                self.applied.set(true);
                self.shown.set(false);
            });
        });
    }

    fn preview(self, item: Rc<Template>) -> AnyElement {
        let steps = self.fields.steps.get_untracked();
        let project = self.fields.project.get_untracked();
        let plan = item.preview(&project, &steps);
        let room = MailTask::MAX_STEPS.saturating_sub(steps.len());
        let warning = if self.fields.task.get_untracked() == TaskStatus::Done {
            Some("office.pattern.closed")
        } else if plan.additions.len() > room {
            Some("office.pattern.capacity")
        } else if plan.additions.is_empty() && plan.project.is_none() {
            Some("office.pattern.nothing")
        } else {
            None
        };
        let header =
            ui::dialog_body()
                .gap_2()
                .child(ui::caption(item.name.clone()))
                .child(ui::note(tr("office.pattern.draft")))
                .child(plan.project.as_ref().map(|project| {
                    ui::note(nsh_core::t!("office.pattern.fill", project = project))
                }))
                .child(
                    (!project.trim().is_empty())
                        .then(|| ui::note(nsh_core::t!("office.pattern.keep", project = project))),
                )
                .child(ui::caption(nsh_core::t!(
                    "office.pattern.summary",
                    add = plan.additions.len(),
                    skip = plan.skipped.len(),
                    room = room
                )))
                .child(warning.map(|key| ui::caution(tr(key))));
        let actions = stored(item.actions.clone());
        let skipped = stored(plan.skipped);
        let rows = nsh_core::element::list(
            move || actions.with(|items| items.len()),
            move |at| {
                dynamic(move || {
                    let row = actions.with(|items| items.get(at.index()).cloned())?;
                    let duplicate = skipped.with(|known| known.contains(&row.title));
                    let label = if duplicate {
                        nsh_core::t!("office.pattern.skip", action = row.title)
                    } else if row.person.is_empty() {
                        nsh_core::t!("office.pattern.add", action = row.title)
                    } else {
                        nsh_core::t!(
                            "office.pattern.owned",
                            action = row.title,
                            owner = row.person
                        )
                    };
                    Some(view().px_5().py_2().child(ui::note(label)))
                })
            },
        )
        .estimated_item_size(px(44.0))
        .flex_1()
        .min_h(px(0.0));
        view()
            .flex_1()
            .min_h(px(0.0))
            .child(scroll().flex_1().min_h(px(0.0)).child(header))
            .child(rows)
            .child(ui::dialog_footer(
                view()
                    .flex_1()
                    .flex_row()
                    .flex_wrap()
                    .gap_2()
                    .justify_end()
                    .child(
                        ui::button(Variant::Outline, tr("common.cancel"))
                            .test_id("templates-back")
                            .disabled(self.locked)
                            .on_press(move || self.close()),
                    )
                    .child(
                        ui::button(Variant::Primary, tr("office.pattern.apply"))
                            .disabled(move || self.locked.get() || warning.is_some())
                            .on_press(move || self.apply(item.clone())),
                    ),
            ))
            .into_element()
    }

    fn dialog(self) -> AnyElement {
        let title = move || {
            tr(match self.page.get() {
                Page::Browse => "office.pattern.title",
                Page::Manage(None) => "office.pattern.new",
                Page::Manage(Some(_)) => "office.pattern.edit",
                Page::Preview(_) => "office.pattern.preview",
            })()
        };
        let close = move || self.close();
        let body = view()
            .min_h(px(0.0))
            .style_when(ui::is_compact, |s| s.flex_1())
            .style_when(
                || !ui::is_compact(),
                |s| s.h(move || px((window().height.0 - 48.0).clamp(0.0, 550.0))),
            )
            .child(ui::dialog_title_with_disabled_close(
                title,
                move || self.locked.get(),
                close,
            ))
            .child(dynamic(move || {
                self.error
                    .get()
                    .map(|error| view().px_5().child(ui::inline_error(error.text())))
            }))
            .child(dynamic(move || {
                Some(match self.page.get() {
                    Page::Browse => self.list(),
                    Page::Manage(old) => untracked(move || self.manage(old)),
                    Page::Preview(item) => untracked(move || self.preview(item)),
                })
            }));
        ui::modal(
            title,
            ui::DIALOG_WIDTH,
            ui::ModalPlacement::Adaptive,
            close,
            body,
        )
        .into_element()
    }
}

pub(super) fn review(
    state: Records,
    source: Option<Rc<Source>>,
    fields: Fields,
    busy: Signal<bool>,
    applied: Signal<bool>,
) -> (Option<AnyElement>, Option<AnyElement>) {
    let Some(source) = source else {
        return (None, None);
    };
    let Some(scope) = state.store.task_scope(source.account) else {
        return (None, None);
    };
    let source = stored(source);
    let scope = stored(scope);
    let shown = signal(false);
    let hint = move || {
        let total = state
            .store
            .task_templates(&scope.get())
            .iter()
            .filter(|item| source.get().matches(item))
            .count();
        if applied.get() {
            tr("office.pattern.added")()
        } else if total > 0 {
            nsh_core::t!("office.pattern.suggestions", count = total)
        } else {
            String::new()
        }
    };
    let entry = ui::setting(tr("office.pattern.title")).hint(hint).control(
        ui::sized_button(Variant::Outline, ButtonSize::Sm, tr("office.pattern.open"))
            .disabled(busy)
            .on_press(move || shown.set(true)),
    );
    let overlay = when(
        move || shown.get(),
        move || {
            Panel {
                state,
                fields,
                scope,
                source,
                applied,
                shown,
                page: signal(Page::Browse),
                locked: signal(false),
                error: signal(None),
            }
            .dialog()
        },
    );
    (
        Some(ui::form().row(entry).into_element()),
        Some(overlay.into_element()),
    )
}
