//! Filter list, draft edits and whole-list saves.

use fluxmail_proto::{Rule, RuleHost, RuleSet};
use nsh_core::prelude::*;

use super::{EditorScope, Load, Provider, feedback, reload_button, rule_form};
use crate::{
    i18n::tr,
    store::Message,
    ui::{self, Icon, Variant},
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum RuleSupport {
    Local,
    Sieve,
    Gmail,
    Outlook,
}

impl RuleSupport {
    fn of(host: RuleHost, provider: Provider) -> Self {
        match (host, provider) {
            (RuleHost::Local | RuleHost::Unavailable, _) => Self::Local,
            (RuleHost::Server, Provider::Gmail) => Self::Gmail,
            (RuleHost::Server, Provider::Outlook) => Self::Outlook,
            _ => Self::Sieve,
        }
    }
}

#[derive(Clone, PartialEq)]
struct RuleEntry {
    key: u64,
    rule: Rule,
}

#[derive(Clone, PartialEq)]
struct Editing {
    key: u64,
    rule: Rule,
}

#[derive(Clone, Copy)]
struct RulesPane {
    scope: EditorScope,
    loaded: Signal<Load<RuleSet>>,
    entries: Signal<Vec<RuleEntry>>,
    editing: Signal<Option<Editing>>,
    error: Signal<Option<Message>>,
    next_key: Stored<u64>,
}

pub(super) fn section(scope: EditorScope, dirty: Signal<bool>) -> impl IntoElement {
    let pane = RulesPane {
        scope,
        loaded: signal(Load::Loading),
        entries: signal(Vec::new()),
        editing: signal(None),
        error: signal(None),
        next_key: stored(0),
    };
    effect(move || dirty.set(pane.dirty()));
    pane.reload();
    let presentation = computed(move || {
        match pane.loaded.with(|value| match value {
            Load::Loading => Ok(None),
            Load::Ready(rules) => Ok(Some((rules.host, rules.editable))),
            Load::Failed(error) => Err(error.clone()),
        }) {
            Ok(None) => Load::Loading,
            Ok(Some(info)) => Load::Ready(info),
            Err(error) => Load::Failed(error),
        }
    });
    ui::section(
        tr("rules.filters"),
        dynamic(move || match presentation.get() {
            Load::Loading => ui::loading_state("rules.loading").into_element(),
            Load::Failed(error) => view()
                .gap_2()
                .child(ui::inline_error(move || error.text()))
                .child(
                    ui::button(Variant::Ghost, tr("common.retry")).on_press(move || pane.reload()),
                )
                .into_element(),
            Load::Ready((host, editable)) => untracked(|| pane.body(host, editable).into_element()),
        }),
    )
}

impl RulesPane {
    fn key(self) -> u64 {
        self.next_key.with(|next| {
            let key = *next;
            *next = next.wrapping_add(1);
            key
        })
    }

    fn reload(self) {
        batch(|| {
            self.loaded.set(Load::Loading);
            self.error.set(None);
        });
        self.scope.spawn(async move {
            let result = self.scope.store.filter_rules(self.scope.account).await;
            match result {
                Ok(rules) => self.receive(rules),
                Err(error) => self.loaded.set(Load::Failed(error)),
            }
        });
    }

    fn receive(self, rules: RuleSet) {
        let entries = rules
            .rules
            .iter()
            .cloned()
            .map(|rule| RuleEntry {
                key: self.key(),
                rule,
            })
            .collect();
        batch(|| {
            self.entries.set(entries);
            self.loaded.set(Load::Ready(rules));
        });
    }

    fn dirty(self) -> bool {
        self.loaded.with(|loaded| match loaded {
            Load::Ready(original) => self.entries.with(|entries| {
                !original
                    .rules
                    .iter()
                    .eq(entries.iter().map(|entry| &entry.rule))
            }),
            _ => false,
        })
    }

    fn save(self) {
        if self.scope.saving.get_untracked() || !untracked(|| self.dirty()) {
            return;
        }
        let Load::Ready(original) = self.loaded.get_untracked() else {
            return;
        };
        let rules = self
            .entries
            .with_untracked(|entries| entries.iter().map(|entry| entry.rule.clone()).collect());
        batch(|| {
            self.scope.saving.set(true);
            self.error.set(None);
        });
        self.scope.spawn(async move {
            let result = self
                .scope
                .store
                .save_filter_rules(self.scope.account, &original, rules)
                .await;
            batch(|| {
                self.scope.saving.set(false);
                match result {
                    Ok(rules) => self.receive(rules),
                    Err(error) => self.error.set(Some(error)),
                }
            });
        });
    }

    fn body(self, host: RuleHost, editable: bool) -> impl IntoElement {
        let support = RuleSupport::of(host, self.scope.provider);
        // Said only where the rules do not simply run on the server as listed.
        let note = match (host, editable) {
            (RuleHost::Sieve, false) => Some("rules.read_only"),
            (_, false) => Some("rules.unavailable"),
            (RuleHost::Local, true) => Some("rules.local"),
            (RuleHost::Server, true) if support == RuleSupport::Gmail => Some("rules.gmail"),
            _ => None,
        };
        let panel = view().gap_3().child(note.map(|note| ui::note(tr(note))));
        if !editable {
            return panel.child(reload_button(self.scope, || false, move || self.reload()));
        }
        panel
            .child(
                when(
                    move || self.entries.with(Vec::is_empty),
                    || ui::note(tr("rules.empty")),
                )
                .otherwise(move || {
                    view().child(each(
                        self.entries,
                        |entry: &RuleEntry| entry.key,
                        move |entry, index| self.row(entry, index, support),
                    ))
                }),
            )
            .child(feedback(self.error))
            .child(
                view()
                    .flex_row()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        ui::button(Variant::Outline, tr("rules.add"))
                            .disabled(self.scope.saving)
                            .on_press(move || {
                                self.editing.set(Some(Editing {
                                    key: self.key(),
                                    rule: rule_form::new_rule(),
                                }))
                            }),
                    )
                    .child(reload_button(
                        self.scope,
                        move || self.dirty(),
                        move || self.reload(),
                    ))
                    .child(view().flex_1())
                    .child(
                        ui::button(Variant::Primary, tr("rules.save"))
                            .disabled(move || self.scope.saving.get() || !self.dirty())
                            .on_press(move || self.save()),
                    ),
            )
            .child(when(
                move || self.editing.with(Option::is_some),
                move || {
                    self.editing
                        .with_untracked(|editing| {
                            editing.as_ref().map(|editing| {
                                let key = editing.key;
                                let initial = editing.rule.clone();
                                rule_form::editor(
                                    self.scope,
                                    support,
                                    initial,
                                    move || self.editing.set(None),
                                    move |rule| {
                                        self.entries.update(|entries| {
                                            if let Some(entry) =
                                                entries.iter_mut().find(|entry| entry.key == key)
                                            {
                                                entry.rule = rule;
                                            } else {
                                                entries.push(RuleEntry { key, rule });
                                            }
                                        });
                                        self.error.set(None);
                                        self.editing.set(None);
                                    },
                                )
                                .into_element()
                            })
                        })
                        .unwrap_or_else(|| view().into_element())
                },
            ))
    }

    fn row(
        self,
        entry: ReadSignal<RuleEntry>,
        index: ReadSignal<usize>,
        support: RuleSupport,
    ) -> impl IntoElement {
        let ordered = support != RuleSupport::Gmail;
        let title = move || {
            entry.with(|entry| {
                if !entry.rule.name.is_empty() {
                    return SharedString::from(entry.rule.name.clone());
                }
                if let [condition] = entry.rule.conditions.as_slice() {
                    return rule_form::condition_label(condition).into();
                }
                nsh_core::t!("rules.unnamed", position = index.get() + 1).into()
            })
        };
        let key = entry.with_untracked(|entry| entry.key);
        ui::list_row(
            index,
            ui::icon(Icon::ListOrdered, ui::IconSize::Sm),
            title,
            move || {
                entry.with(|entry| {
                    let actions = &entry.rule.actions;
                    (!actions.is_empty()).then(|| {
                        actions
                            .iter()
                            .map(rule_form::action_label)
                            .collect::<Vec<_>>()
                            .join(&nsh_core::t!("rules.action_separator"))
                            .into()
                    })
                })
            },
            ui::list_status(
                move || {
                    entry.with(|entry| {
                        if entry.rule.enabled {
                            nsh_core::t!("rules.enabled")
                        } else {
                            nsh_core::t!("rules.disabled")
                        }
                    })
                },
                || false,
            ),
            view()
                .flex_row()
                .flex_wrap()
                .gap_1()
                .child(
                    ui::button(Variant::Ghost, tr("rules.edit"))
                        .disabled(self.scope.saving)
                        .on_press(move || {
                            self.editing.set(Some(Editing {
                                key,
                                rule: entry.with_untracked(|entry| entry.rule.clone()),
                            }))
                        }),
                )
                .child(ordered.then(|| {
                    ui::button(Variant::Ghost, move || {
                        entry.with(|entry| {
                            if entry.rule.enabled {
                                nsh_core::t!("rules.disable")
                            } else {
                                nsh_core::t!("rules.enable")
                            }
                        })
                    })
                    .disabled(self.scope.saving)
                    .on_press(move || {
                        self.change(key, |entries, at| {
                            if let Some(entry) = entries.get_mut(at) {
                                entry.rule.enabled = !entry.rule.enabled;
                            }
                        });
                    })
                }))
                .child(ordered.then(|| {
                    ui::button(Variant::Ghost, tr("rules.up"))
                        .disabled(move || self.scope.saving.get() || index.get() == 0)
                        .on_press(move || self.move_entry(key, -1))
                }))
                .child(ordered.then(|| {
                    ui::button(Variant::Ghost, tr("rules.down"))
                        .disabled(move || {
                            self.scope.saving.get()
                                || index.get() + 1 >= self.entries.with(Vec::len)
                        })
                        .on_press(move || self.move_entry(key, 1))
                }))
                .child(
                    ui::button(Variant::Danger, tr("rules.remove"))
                        .disabled(self.scope.saving)
                        .on_press(move || {
                            self.change(key, |entries, at| {
                                entries.remove(at);
                            })
                        }),
                ),
        )
    }

    fn move_entry(self, key: u64, by: isize) {
        self.change(key, |entries, at| {
            if let Some(to) = at.checked_add_signed(by).filter(|&to| to < entries.len()) {
                entries.swap(at, to);
            }
        });
    }

    fn change(self, key: u64, change: impl FnOnce(&mut Vec<RuleEntry>, usize)) {
        self.entries.update(|entries| {
            if let Some(at) = entries.iter().position(|entry| entry.key == key) {
                change(entries, at);
            }
        });
        self.error.set(None);
    }
}
