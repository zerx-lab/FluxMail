//! One rule's form. The list is changed only when the form is applied.

mod actions;
mod conditions;

use fluxmail_proto::{Rule, RuleAction, RuleCondition};
use nsh_core::prelude::*;

use super::{EditorScope, filters::RuleSupport};
use crate::{
    i18n::tr,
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
    let error = signal(None::<&'static str>);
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
    let commit = move || match render() {
        Ok(rule) => apply(rule),
        Err(key) => error.set(Some(key)),
    };
    let compact = !is_desktop() && window().width.0 < 600.0;
    ui::modal(
        tr("rules.editor"),
        ui::DIALOG_WIDTH,
        if compact {
            ModalPlacement::Fill
        } else {
            ModalPlacement::Center
        },
        close,
        view()
            .min_h(px(0.0))
            .when(compact, |panel| panel.flex_1())
            .when(!compact, |panel| {
                panel.h(move || px((window().height.0 - 48.0).clamp(0.0, 680.0)))
            })
            .child(ui::dialog_header(tr("rules.editor"), close))
            .child(
                scroll().flex_1().min_h(px(0.0)).child(
                    ui::dialog_body()
                        .gap_5()
                        .child(
                            (support != RuleSupport::Gmail)
                                .then(|| ui::text_field("rules.name", name).auto_focus()),
                        )
                        .child(ui::section(
                            tr("rules.conditions"),
                            view()
                                .gap_3()
                                .child((support != RuleSupport::Gmail).then(|| {
                                    super::pick_option(
                                        "rules.match",
                                        all,
                                        [(true, "rules.all"), (false, "rules.any")],
                                    )
                                }))
                                .child(when(
                                    move || conditions.with(Vec::is_empty),
                                    || ui::note(tr("rules.every_message")),
                                ))
                                .child(each(conditions, conditions::Line::key, move |entry, _| {
                                    let line = entry.get_untracked();
                                    conditions::row(line, support, move || {
                                        conditions.update(|lines| {
                                            lines.retain(|item| item.key() != line.key())
                                        })
                                    })
                                }))
                                .child(
                                    ui::button(Variant::Outline, tr("rules.add_condition"))
                                        .self_start()
                                        .on_press(move || {
                                            let line =
                                                conditions::Line::new(key(), conditions::blank());
                                            conditions.update(|lines| lines.push(line));
                                        }),
                                ),
                        ))
                        .child(ui::section(
                            tr("rules.actions"),
                            view()
                                .gap_3()
                                .child(each(actions, actions::Line::key, move |entry, _| {
                                    let line = entry.get_untracked();
                                    actions::row(line, scope, support, move || {
                                        actions.update(|lines| {
                                            lines.retain(|item| item.key() != line.key())
                                        })
                                    })
                                }))
                                .child(
                                    ui::button(Variant::Outline, tr("rules.add_action"))
                                        .self_start()
                                        .on_press(move || {
                                            let line =
                                                actions::Line::new(key(), RuleAction::MarkRead);
                                            actions.update(|lines| lines.push(line));
                                        }),
                                ),
                        ))
                        .child((support != RuleSupport::Gmail).then(|| {
                            ui::switch_row(
                                "rules.stop",
                                None,
                                move || stop.get(),
                                move |next| stop.set(next),
                            )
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
                            .child(ui::button(Variant::Ghost, tr("common.cancel")).on_press(close))
                            .child(
                                ui::button(Variant::Primary, tr("rules.apply")).on_press(commit),
                            ),
                    ),
            )),
    )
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
