//! One rule's form. The list is changed only when the form is applied.

mod actions;
mod conditions;

use std::rc::Rc;

use fluxmail_proto::{Rule, RuleAction, RuleCondition};
use nsh_base::theme;
use nsh_core::{element::linked_signal, prelude::*};

use super::{EditorScope, filters::RuleSupport};
use crate::{
    i18n::tr,
    nav::Tab,
    ui::{self, ModalPlacement, Variant},
};

pub(super) use actions::action_label;
pub(super) use conditions::condition_label;

pub(super) fn new_rule() -> Rule {
    Rule {
        id: None,
        name: String::new(),
        enabled: true,
        all: true,
        conditions: vec![conditions::blank()],
        actions: vec![RuleAction::MarkRead],
        stop: false,
    }
}

/// Compare raw fields without cloning text on each keystroke. A new rule's
/// blank condition is invalid, but is not an edit until an input changes.
struct Initial<T, const N: usize> {
    options: T,
    text: [String; N],
}

impl<T: PartialEq, const N: usize> Initial<T, N> {
    fn capture((options, fields): (T, [Signal<String>; N])) -> Self {
        Self {
            options,
            text: fields.map(|field| field.get_untracked()),
        }
    }

    fn changed(&self, (options, fields): (T, [Signal<String>; N])) -> bool {
        self.options != options
            || fields
                .iter()
                .zip(&self.text)
                .any(|(field, initial)| field.with(|value| value != initial))
    }
}

pub(super) fn editor(
    scope: EditorScope,
    support: RuleSupport,
    rule: Rule,
    close: impl Fn() + Copy + 'static,
    apply: impl Fn(Rule) + 'static,
) -> impl IntoElement {
    let Rule {
        id,
        name,
        enabled,
        all,
        conditions,
        actions,
        stop,
    } = rule;
    let name = signal(name);
    let all = signal(all);
    let stop = signal(stop);
    let next = stored(0_u64);
    let key = move || {
        next.with(|next| {
            let key = *next;
            *next = next.wrapping_add(1);
            key
        })
    };
    let conditions = signal(
        conditions
            .into_iter()
            .map(|value| conditions::Line::new(key(), value))
            .collect::<Vec<_>>(),
    );
    let actions = signal(
        actions
            .into_iter()
            .map(|value| actions::Line::new(key(), value))
            .collect::<Vec<_>>(),
    );
    let initial_name = name.get_untracked();
    let initial_all = all.get_untracked();
    let initial_stop = stop.get_untracked();
    let initial_conditions = conditions.with_untracked(|lines| {
        lines
            .iter()
            .map(|line| Initial::capture(line.inputs()))
            .collect::<Vec<_>>()
    });
    let initial_actions = actions.with_untracked(|lines| {
        lines
            .iter()
            .map(|line| Initial::capture(line.inputs()))
            .collect::<Vec<_>>()
    });
    let changed = computed(move || {
        name.with(|value| value != &initial_name)
            || all.get() != initial_all
            || stop.get() != initial_stop
            || conditions.with(|lines| {
                lines.len() != initial_conditions.len()
                    || lines
                        .iter()
                        .zip(&initial_conditions)
                        .any(|(line, initial)| initial.changed(line.inputs()))
            })
            || actions.with(|lines| {
                lines.len() != initial_actions.len()
                    || lines
                        .iter()
                        .zip(&initial_actions)
                        .any(|(line, initial)| initial.changed(line.inputs()))
            })
    });
    effect(move || scope.form_dirty.set(changed.get()));
    cleanup(move || {
        scope.form_dirty.try_set(false);
    });
    let confirming = stored(false);
    let owner = Owner::current();
    let dismiss = move || {
        if confirming.get() {
            return;
        }
        if !changed.get_untracked() {
            close();
            return;
        }
        confirming.replace(true);
        owner.run(|| {
            spawn(async move {
                let discard = super::discard_pending(scope.store).await;
                confirming.replace(false);
                if discard {
                    close();
                }
            });
        });
    };
    let error = linked_signal(move || {
        let track = |text: Signal<String>| text.with(|_| ());
        track(name);
        all.get();
        stop.get();
        conditions.with(|lines| {
            for line in lines {
                line.inputs().1.into_iter().for_each(track);
            }
        });
        actions.with(|lines| {
            for line in lines {
                line.inputs().1.into_iter().for_each(track);
            }
        });
        None::<&'static str>
    });
    let render = move || -> Result<Rule, &'static str> {
        let name = name.get_untracked().trim().to_owned();
        if support == RuleSupport::Outlook && name.is_empty() {
            return Err("rules.error.name");
        }
        let conditions: Vec<RuleCondition> = conditions.with_untracked(|lines| {
            lines
                .iter()
                .map(conditions::Line::value)
                .collect::<Result<_, _>>()
        })?;
        if support == RuleSupport::Gmail && conditions.is_empty() {
            return Err("rules.error.condition");
        }
        let actions: Vec<RuleAction> = actions.with_untracked(|lines| {
            lines
                .iter()
                .map(actions::Line::value)
                .collect::<Result<_, _>>()
        })?;
        if actions.is_empty() && !stop.get_untracked() {
            return Err("rules.error.action");
        }
        Ok(Rule {
            id: id.clone(),
            name,
            enabled,
            all: all.get_untracked(),
            conditions,
            actions,
            stop: stop.get_untracked(),
        })
    };
    let commit: Rc<dyn Fn()> = Rc::new(move || match render() {
        Ok(rule) => apply(rule),
        Err(key) => error.set(Some(key)),
    });
    // A dialog lives above the workbench. Keep its fields, not its keyboard
    // or presentation, while the settings tab is in the background.
    let modal = move || {
        ui::modal(
            tr("rules.editor"),
            ui::FORM_DIALOG_WIDTH,
            ModalPlacement::Adaptive,
            dismiss,
            view()
                .min_h(px(0.0))
                .style_when(ui::is_compact, |s| s.flex_1())
                .style_when(
                    || !ui::is_compact(),
                    |s| s.h(move || px((window().height.0 - 48.0).clamp(0.0, 680.0))),
                )
                .child(ui::dialog_title(tr("rules.editor"), dismiss))
                .child(
                    scroll().flex_1().min_h(px(0.0)).child(
                        ui::dialog_body()
                            .gap_6()
                            .child((support != RuleSupport::Gmail).then(|| {
                                let commit = Rc::clone(&commit);
                                ui::form().row(
                                    ui::text_field("rules.name", name)
                                        .inline()
                                        .auto_focus()
                                        .on_submit(move || commit()),
                                )
                            }))
                            .child(ui::form_section(tr("rules.conditions"), {
                                let mut form = ui::form();
                                if support != RuleSupport::Gmail {
                                    form = form.row(super::pick_option(
                                        "rules.match",
                                        all,
                                        [(true, "rules.all"), (false, "rules.any")],
                                    ));
                                }
                                form.row(
                                    view()
                                        .gap_2()
                                        .child(when(
                                            move || conditions.with(Vec::is_empty),
                                            || ui::note(tr("rules.every_message")),
                                        ))
                                        .child(view().child(each(
                                            conditions,
                                            conditions::Line::key,
                                            {
                                                let commit = Rc::clone(&commit);
                                                move |entry, index| {
                                                    let line = entry.get_untracked();
                                                    let submit = Rc::clone(&commit);
                                                    line_block(
                                                        index,
                                                        conditions::row(
                                                            line,
                                                            support,
                                                            submit,
                                                            move || {
                                                                conditions.update(|lines| {
                                                                    lines.retain(|item| {
                                                                        item.key() != line.key()
                                                                    })
                                                                })
                                                            },
                                                        ),
                                                    )
                                                }
                                            },
                                        )))
                                        .child(
                                            ui::button(Variant::Outline, tr("rules.add_condition"))
                                                .self_start()
                                                .on_press(move || {
                                                    let line = owner.run(|| {
                                                        conditions::Line::new(
                                                            key(),
                                                            conditions::blank(),
                                                        )
                                                    });
                                                    conditions.update(|lines| lines.push(line));
                                                }),
                                        ),
                                )
                            }))
                            .child(ui::form_section(
                                tr("rules.actions"),
                                ui::form().row(
                                    view()
                                        .gap_2()
                                        .child(view().child(each(actions, actions::Line::key, {
                                            let commit = Rc::clone(&commit);
                                            move |entry, index| {
                                                let line = entry.get_untracked();
                                                let submit = Rc::clone(&commit);
                                                line_block(
                                                    index,
                                                    actions::row(
                                                        line,
                                                        scope,
                                                        support,
                                                        submit,
                                                        move || {
                                                            actions.update(|lines| {
                                                                lines.retain(|item| {
                                                                    item.key() != line.key()
                                                                })
                                                            })
                                                        },
                                                    ),
                                                )
                                            }
                                        })))
                                        .child(
                                            ui::button(Variant::Outline, tr("rules.add_action"))
                                                .self_start()
                                                .on_press(move || {
                                                    let line = owner.run(|| {
                                                        actions::Line::new(
                                                            key(),
                                                            RuleAction::MarkRead,
                                                        )
                                                    });
                                                    actions.update(|lines| lines.push(line));
                                                }),
                                        ),
                                ),
                            ))
                            .child((support != RuleSupport::Gmail).then(|| {
                                ui::form().row(ui::switch_row(
                                    "rules.stop",
                                    None,
                                    move || stop.get(),
                                    move |next| stop.set(next),
                                ))
                            })),
                    ),
                )
                .child(ui::dialog_footer(
                    view()
                        .w_full()
                        .gap_2()
                        .child(when(
                            move || error.with(Option::is_some),
                            move || {
                                ui::inline_error(move || {
                                    error.with(|key| {
                                        key.map(|key| nsh_core::t!(key)).unwrap_or_default()
                                    })
                                })
                            },
                        ))
                        .child(
                            view()
                                .flex_row()
                                .justify_end()
                                .gap_2()
                                .child(
                                    ui::button(Variant::Outline, tr("common.cancel"))
                                        .on_press(close),
                                )
                                .child(ui::button(Variant::Primary, tr("rules.apply")).on_press({
                                    let commit = Rc::clone(&commit);
                                    move || commit()
                                })),
                        ),
                )),
        )
    };
    when(
        move || !scope.nav.has_account_rail() || scope.nav.active() == Tab::Settings,
        modal,
    )
}

/// One condition or action among its neighbours, a hairline setting it off.
fn line_block(index: ReadSignal<usize>, line: impl IntoElement) -> impl IntoElement {
    view()
        .py_2()
        .style_when(
            move || index.get() > 0,
            |style| {
                style
                    .border_t(ui::HAIRLINE)
                    .border_color(move || theme().border)
            },
        )
        .child(line)
}

fn match_label(how: fluxmail_proto::MatchKind) -> &'static str {
    use fluxmail_proto::MatchKind;
    match how {
        MatchKind::Contains => "rules.contains",
        MatchKind::Is => "rules.is",
        MatchKind::Matches => "rules.matches",
        MatchKind::Regex => "rules.regex",
    }
}

fn match_picker(
    selected: Signal<fluxmail_proto::MatchKind>,
    modes: impl IntoIterator<Item = fluxmail_proto::MatchKind>,
) -> impl IntoElement {
    super::pick_option(
        "rules.match_kind",
        selected,
        modes.into_iter().map(|mode| (mode, match_label(mode))),
    )
}
