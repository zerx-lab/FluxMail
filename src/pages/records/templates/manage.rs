//! Save exactly the reusable fields the person inspected. Editing a rule
//! from another email must never replace the checklist with that email's.

use super::{Page, Panel, Template, Variant, tr, ui};
use crate::store::task_templates::Action;
use nsh_core::prelude::*;
use std::rc::Rc;

impl Panel {
    pub(super) fn delete(self, item: Stored<Template>) {
        if self.locked.get_untracked() || !self.current() {
            return;
        }
        self.locked.set(true);
        self.error.set(None);
        let prior = item.get();
        spawn(async move {
            let answer = ui::confirm_destructive(
                nsh_core::t!("office.pattern.confirm", name = &prior.name),
                "office.pattern.remove_hint",
                "office.pattern.delete",
            )
            .await;
            if !self.current() {
                return;
            }
            self.locked.set(false);
            match answer {
                Ok(true) => {
                    if let Err(key) =
                        self.state
                            .store
                            .change_task_template(&self.scope.get(), Some(&prior), None)
                    {
                        self.show_error(key);
                    }
                }
                Ok(false) => {}
                Err(err) => self.error.set(Some(err)),
            }
        });
    }

    fn save(self, prior: Option<Rc<Template>>, rule: Template) {
        if self.locked.get_untracked() || !self.current() {
            return;
        }
        if let Err(key) = rule.validate() {
            self.show_error(key);
            return;
        }
        self.locked.set(true);
        self.error.set(None);
        let source = self.source.get();
        spawn(async move {
            let valid = source.verify(self.state.store).await;
            if !self.current() {
                return;
            }
            self.locked.set(false);
            if let Err(error) = valid {
                self.error.set(Some(error));
                return;
            }
            match self.state.store.change_task_template(
                &self.scope.get(),
                prior.as_deref(),
                Some(rule),
            ) {
                Ok(()) => self.go(Page::Browse),
                Err(key) => self.show_error(key),
            }
        });
    }

    pub(super) fn manage(self, old: Option<Rc<Template>>) -> AnyElement {
        let name = signal(
            old.as_ref()
                .map(|entry| entry.name.clone())
                .unwrap_or_default(),
        );
        let sender = signal(
            old.as_ref()
                .map(|entry| entry.sender.clone())
                .unwrap_or_else(|| self.source.get().sender.clone()),
        );
        let phrase = signal(
            old.as_ref()
                .map(|entry| entry.phrase.clone())
                .unwrap_or_default(),
        );
        let project = signal(
            old.as_ref()
                .map(|entry| entry.project.clone())
                .unwrap_or_else(|| self.fields.project.get_untracked()),
        );
        let actions = stored(
            old.as_ref()
                .map(|entry| entry.actions.clone())
                .unwrap_or_else(|| {
                    self.fields
                        .steps
                        .get_untracked()
                        .into_iter()
                        .map(|step| Action {
                            title: step.title,
                            person: step.person,
                        })
                        .collect()
                }),
        );
        let show = signal(old.is_some());
        let can_copy =
            old.is_none() && actions.with(|items| items.iter().any(|item| !item.person.is_empty()));
        let summary = ui::dialog_body()
            .gap_2()
            .child(ui::note(tr(if old.is_some() {
                "office.pattern.edit_hint"
            } else {
                "office.pattern.new_hint"
            })))
            .child(
                ui::form()
                    .row(
                        ui::text_field("office.pattern.name", name)
                            .disabled(move || self.locked.get()),
                    )
                    .row(
                        ui::text_field("office.pattern.sender", sender)
                            .optional()
                            .disabled(move || self.locked.get()),
                    )
                    .row(
                        ui::text_field("office.pattern.phrase", phrase)
                            .optional()
                            .disabled(move || self.locked.get()),
                    )
                    .row(
                        ui::text_field("office.pattern.project", project)
                            .optional()
                            .disabled(move || self.locked.get()),
                    ),
            )
            .child(ui::note(tr("office.pattern.require")))
            .child(can_copy.then(|| {
                ui::switch_row(
                    "office.pattern.owners",
                    None,
                    move || show.get(),
                    move |enabled| show.set(enabled),
                )
                .disabled(move || self.locked.get())
            }))
            .child(ui::caption(nsh_core::t!(
                "office.pattern.count",
                count = actions.with(|items| items.len())
            )));
        let rows = nsh_core::element::list(
            move || actions.with(|items| items.len()),
            move |at| {
                dynamic(move || {
                    let action = actions.with(|rows| rows.get(at.index()).cloned())?;
                    let label = if show.get() && !action.person.is_empty() {
                        nsh_core::t!(
                            "office.pattern.with_owner",
                            action = action.title,
                            owner = action.person
                        )
                    } else {
                        action.title
                    };
                    Some(view().px_5().py_2().child(ui::note(label)))
                })
            },
        )
        .estimated_item_size(px(44.0))
        .flex_1()
        .min_h(px(0.0));
        let commit = move || {
            let mut items = actions.get();
            if !show.get_untracked() {
                for item in &mut items {
                    item.person.clear();
                }
            }
            self.save(
                old.clone(),
                Template {
                    name: name.get_untracked().trim().to_owned(),
                    sender: sender.get_untracked().trim().to_owned(),
                    phrase: phrase.get_untracked().trim().to_owned(),
                    project: project.get_untracked().trim().to_owned(),
                    actions: items,
                },
            );
        };
        view()
            .flex_1()
            .min_h(px(0.0))
            .child(
                scroll()
                    .keyboard_taps(KeyboardTaps::Handled)
                    .min_h(px(0.0))
                    .flex_1()
                    .flex_grow(3.0)
                    .child(summary),
            )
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
                            .disabled(move || self.locked.get())
                            .on_press(move || self.close()),
                    )
                    .child(
                        ui::button(Variant::Primary, tr("office.pattern.save"))
                            .disabled(move || self.locked.get())
                            .on_press(commit),
                    ),
            ))
            .into_element()
    }
}
