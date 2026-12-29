//! The folders' cleanup rules: what happens to mail once it is old.

use fluxmail_proto::{MailboxId, RetentionAction, RetentionPolicy};
use nsh_core::prelude::*;

use super::{folder_label, folder_name, form_dialog};
use crate::{
    i18n::tr,
    nav::folder_sort_rank,
    pages::accounts::guard::hold_settings,
    store::{Message, Store, use_preferences},
    ui::{self, Icon, Variant},
};

const DEFAULT_DAYS: u32 = 90;

/// The rule being written: a new one, or a folder's present one.
#[derive(Clone, Copy, PartialEq)]
enum Editing {
    New,
    Rule(RetentionPolicy),
}

/// The form's values, compared to tell whether something would be lost.
#[derive(Clone, PartialEq)]
struct Draft {
    mailbox: Option<MailboxId>,
    days: String,
    action: RetentionAction,
    only_read: bool,
    skip_flagged: bool,
}

impl Draft {
    fn of(editing: Editing) -> Self {
        match editing {
            Editing::New => Self {
                mailbox: None,
                days: DEFAULT_DAYS.to_string(),
                action: RetentionAction::Trash,
                only_read: true,
                skip_flagged: true,
            },
            Editing::Rule(policy) => Self {
                mailbox: Some(policy.mailbox),
                days: policy.older_than_days.to_string(),
                action: policy.action,
                only_read: policy.only_read,
                skip_flagged: policy.skip_flagged,
            },
        }
    }

    fn policy(&self) -> Result<RetentionPolicy, &'static str> {
        let older_than_days = self
            .days
            .trim()
            .parse()
            .ok()
            .filter(|days| (1..=RetentionPolicy::MAX_DAYS).contains(days))
            .ok_or("data.retention.days_invalid")?;
        Ok(RetentionPolicy {
            mailbox: self.mailbox.ok_or("data.retention.choose_folder")?,
            older_than_days,
            action: self.action,
            archive: None,
            only_read: self.only_read,
            skip_flagged: self.skip_flagged,
        })
    }
}

fn action_label(action: RetentionAction) -> &'static str {
    match action {
        RetentionAction::Archive => "data.retention.archive",
        RetentionAction::Trash => "data.retention.trash",
        RetentionAction::Delete => "data.retention.delete",
    }
}

/// What the rule does from now on. `target` is the folder it moves mail to,
/// which archiving names: it can be the server's or one the person chose
/// (tracked).
fn consequence(store: Store, action: RetentionAction, target: Option<MailboxId>) -> String {
    match (action, target) {
        (RetentionAction::Archive, Some(folder)) => nsh_core::t!(
            "data.retention.archive_consequence_to",
            folder = folder_name(store, folder)
        ),
        (RetentionAction::Archive, None) => nsh_core::t!("data.retention.archive_consequence"),
        (RetentionAction::Trash, _) => nsh_core::t!("data.retention.trash_consequence"),
        (RetentionAction::Delete, _) => nsh_core::t!("data.retention.delete_consequence"),
    }
}

/// What a stored rule does and when, naming the folder it archives in
/// (tracked).
fn summary(store: Store, policy: RetentionPolicy) -> String {
    let archive = (policy.action == RetentionAction::Archive)
        .then(|| store.retention_target(policy.mailbox, policy.action, policy.archive))
        .and_then(Result::ok)
        .flatten();
    let action = match archive {
        Some(folder) => nsh_core::t!(
            "data.retention.archive_to",
            folder = folder_name(store, folder)
        ),
        None => nsh_core::t!(action_label(policy.action)),
    };
    if policy.older_than_days == 1 {
        nsh_core::t!("data.retention.summary_one", action = action)
    } else {
        nsh_core::t!(
            "data.retention.summary",
            action = action,
            days = policy.older_than_days
        )
    }
}

/// What turning the rule on does at once: `matching` is how many messages it
/// takes now and whether there are more, `None` while that is not known.
fn effect_now(action: RetentionAction, matching: Option<(usize, bool)>) -> String {
    let count = match matching {
        Some((count, true)) => nsh_core::t!("data.retention.more_than", count = count),
        Some((count, false)) => count.to_string(),
        None => String::new(),
    };
    nsh_core::t!(
        effect_key(action, matching.map(|(count, _)| count)),
        count = count
    )
}

fn effect_key(action: RetentionAction, matching: Option<usize>) -> &'static str {
    match (matching, action) {
        (None, _) => "data.retention.now_unknown",
        (Some(0), _) => "data.retention.matches_none",
        (Some(_), RetentionAction::Archive) => "data.retention.now_archive",
        (Some(_), RetentionAction::Trash) => "data.retention.now_trash",
        (Some(_), RetentionAction::Delete) => "data.retention.now_delete",
    }
}

fn confirm_action(action: RetentionAction) -> &'static str {
    match action {
        RetentionAction::Archive | RetentionAction::Trash => "data.retention.confirm_action",
        RetentionAction::Delete => "data.retention.confirm_delete",
    }
}

pub(super) fn section(store: Store) -> impl IntoElement {
    let editing = signal(None::<Editing>);
    let failed = signal(None::<Message>);
    let load = move || {
        failed.set(None);
        spawn(async move {
            if let Err(message) = store.load_retention().await {
                failed.set(Some(message));
            }
        });
    };
    load();
    let loaded = computed(move || store.retention().is_some());
    ui::section(
        tr("data.retention.title"),
        view()
            .gap_4()
            .child(ui::note(tr("data.retention.about")))
            .child(dynamic(move || {
                if loaded.get() {
                    return untracked(|| rules(store, editing).into_element());
                }
                match failed.get() {
                    Some(message) => view()
                        .gap_2()
                        .child(ui::inline_error(move || message.text()))
                        .child(
                            ui::button(Variant::Outline, tr("common.retry"))
                                .self_start()
                                .on_press(load),
                        )
                        .into_element(),
                    None => ui::loading_state("data.retention.loading").into_element(),
                }
            }))
            .child(when(
                move || editing.with(Option::is_some),
                move || {
                    editing
                        .get_untracked()
                        // A saved rule may outlive the page it was made on.
                        .map(|now| {
                            editor(store, now, move || {
                                editing.try_set(None);
                            })
                        })
                },
            )),
    )
}

fn rules(store: Store, editing: Signal<Option<Editing>>) -> impl IntoElement {
    let policies = move || store.retention().unwrap_or_default();
    view()
        .gap_4()
        .child(
            when(
                move || policies().is_empty(),
                || ui::note(tr("data.retention.empty")),
            )
            .otherwise(move || {
                ui::list(each(
                    policies,
                    |policy: &RetentionPolicy| policy.mailbox.get(),
                    move |policy, index| row(store, policy, index, editing),
                ))
            }),
        )
        .child(
            ui::button(Variant::Outline, tr("data.retention.add"))
                .self_start()
                .on_press(move || editing.set(Some(Editing::New))),
        )
}

fn row(
    store: Store,
    policy: ReadSignal<RetentionPolicy>,
    index: ReadSignal<usize>,
    editing: Signal<Option<Editing>>,
) -> impl IntoElement {
    let mailbox = policy.with_untracked(|policy| policy.mailbox);
    let busy = signal(false);
    let named = move |key: &'static str| {
        move || {
            Some(SharedString::from(nsh_core::t!(
                key,
                folder = folder_name(store, mailbox)
            )))
        }
    };
    let remove = move || {
        if busy.get_untracked() {
            return;
        }
        busy.set(true);
        store.run_operation(async move {
            let result = store.remove_retention(mailbox).await;
            busy.try_set(false);
            if let Err(message) = result {
                store.report("data.retention.failed", message);
            }
        });
    };
    ui::list_row(
        index,
        ui::icon(Icon::Clock, ui::IconSize::Sm),
        move || SharedString::from(folder_name(store, mailbox)),
        move || Some(summary(store, policy.get()).into()),
        ui::list_status(
            move || {
                store
                    .folder_account(mailbox)
                    .map(|account| store.folder_account_address(account))
                    .unwrap_or_default()
            },
            || false,
        ),
        view()
            .flex_row()
            .flex_wrap()
            .gap_2()
            .child(
                ui::button(Variant::Outline, tr("data.retention.edit"))
                    .accessibility_label(named("data.retention.edit_name"))
                    .disabled(busy)
                    .on_press(move || editing.set(Some(Editing::Rule(policy.get_untracked())))),
            )
            .child(
                ui::button(Variant::Ghost, tr("data.retention.remove"))
                    .accessibility_label(named("data.retention.remove_name"))
                    .disabled(busy)
                    .on_press(remove),
            ),
    )
}

fn editor(store: Store, editing: Editing, close: impl Fn() + Copy + 'static) -> impl IntoElement {
    let initial = Draft::of(editing);
    let mailbox = signal(initial.mailbox);
    let days = signal(initial.days.clone());
    let action = signal(initial.action);
    let only_read = signal(initial.only_read);
    let skip_flagged = signal(initial.skip_flagged);
    let draft = computed(move || Draft {
        mailbox: mailbox.get(),
        days: days.get(),
        action: action.get(),
        only_read: only_read.get(),
        skip_flagged: skip_flagged.get(),
    });
    let saving = signal(false);
    let asking = signal(false);
    let issue = signal(None::<Message>);
    // A changed form is another attempt.
    effect(move || {
        draft.with(|_| ());
        issue.set(None);
    });
    // The rule archives where the Archive button does.
    let prefs = use_preferences();
    let archive = move || prefs.archive_folder(store.folder_account(mailbox.get()?)?);
    let target = computed(move || {
        mailbox.get().map_or(Ok(None), |mailbox| {
            store.retention_target(mailbox, action.get(), archive())
        })
    });
    let refusal = computed(move || target.get().err());
    let ready = computed(move || {
        let target = target.get().ok()?;
        let policy = draft.with(Draft::policy).ok()?;
        Some(RetentionPolicy {
            archive: archive().filter(|chosen| Some(*chosen) == target),
            ..policy
        })
    });
    let matches = resource(
        move || {
            Some((
                ready.get()?,
                store.mail_revision(),
                store.attachment_revision(),
            ))
        },
        move |(policy, _, _), _| async move { store.retention_matches(policy).await },
    );
    let ask = move |leave: Box<dyn FnOnce()>| {
        if saving.get_untracked() || asking.get_untracked() {
            return;
        }
        asking.set(true);
        store.run_operation(async move {
            let answer = ui::confirm_destructive(
                nsh_core::t!("rules.discard.title"),
                "rules.discard.detail",
                "rules.discard.action",
            )
            .await;
            asking.try_set(false);
            match answer {
                Ok(true) => leave(),
                Ok(false) => {}
                Err(message) => store.report("rules.discard.title", message),
            }
        });
    };
    let changed = computed(move || draft.with(|draft| *draft != initial));
    hold_settings(move || changed.get(), ask);
    let dismiss = move || {
        if changed.get_untracked() {
            ask(Box::new(close));
        } else if !saving.get_untracked() && !asking.get_untracked() {
            close();
        }
    };
    let save = move || {
        let Some(policy) = ready.get_untracked() else {
            return;
        };
        if saving.get_untracked() || asking.get_untracked() {
            return;
        }
        asking.set(true);
        let (title, effects) = untracked(|| {
            // A count that failed may leave the one of an earlier form.
            let matching = if matches.loading() || matches.with_error(|error| error.is_some()) {
                None
            } else {
                matches.with(|found| found.copied())
            };
            (
                nsh_core::t!(
                    "data.retention.confirm",
                    folder = folder_name(store, policy.mailbox)
                ),
                format!(
                    "{}\n\n{}",
                    effect_now(policy.action, matching),
                    consequence(store, policy.action, target.get().ok().flatten())
                ),
            )
        });
        store.run_operation(async move {
            let answer =
                ui::confirm_destructive_text(title, effects, confirm_action(policy.action)).await;
            asking.try_set(false);
            let result = match answer {
                Ok(false) => return,
                Ok(true) => {
                    saving.try_set(true);
                    store.set_retention(policy).await
                }
                Err(message) => Err(message),
            };
            batch(|| {
                saving.try_set(false);
                match result {
                    Ok(()) => close(),
                    Err(message) if issue.try_get().is_some() => issue.set(Some(message)),
                    Err(message) => store.report("data.retention.failed", message),
                }
            });
        });
    };
    let title = match editing {
        Editing::New => "data.retention.new_title",
        Editing::Rule(_) => "data.retention.edit_title",
    };
    let busy = move || saving.get() || asking.get();
    form_dialog(
        title,
        dismiss,
        ui::dialog_body()
            .gap_4()
            .child(match editing {
                Editing::New => folder_field(store, mailbox).into_element(),
                Editing::Rule(policy) => view()
                    .gap_1()
                    .child(ui::caption(tr("data.mail.folder")))
                    .child(ui::note(move || folder_name(store, policy.mailbox)))
                    .into_element(),
            })
            .child(ui::text_field("data.retention.days", days))
            .child(when(
                move || {
                    days.with(|days| {
                        !days
                            .trim()
                            .parse::<u32>()
                            .is_ok_and(|days| (1..=RetentionPolicy::MAX_DAYS).contains(&days))
                    })
                },
                || ui::inline_error(tr("data.retention.days_invalid")),
            ))
            .child(
                view()
                    .gap_1()
                    .child(ui::caption(tr("data.retention.action")))
                    .child(
                        ui::choice(
                            "data.retention.action",
                            [
                                RetentionAction::Archive,
                                RetentionAction::Trash,
                                RetentionAction::Delete,
                            ]
                            .into_iter()
                            .map(|action| ui::option(action, action_label(action)))
                            .collect(),
                            move || action.get(),
                            move |next| action.set(next),
                        )
                        .stacked(),
                    )
                    .child(ui::note(move || {
                        consequence(store, action.get(), target.get().ok().flatten())
                    })),
            )
            .child(when(
                move || refusal.get().is_some(),
                move || {
                    ui::inline_error(move || {
                        refusal
                            .get()
                            .map(|key| nsh_core::t!(key))
                            .unwrap_or_default()
                    })
                },
            ))
            .child(ui::switch_row(
                "data.retention.only_read",
                None,
                move || only_read.get(),
                move |next| only_read.set(next),
            ))
            .child(ui::switch_row(
                "data.retention.skip_flagged",
                None,
                move || skip_flagged.get(),
                move |next| skip_flagged.set(next),
            ))
            .child(when(
                move || ready.get().is_some(),
                move || {
                    ui::note(move || {
                        if matches.loading() {
                            return nsh_core::t!("data.retention.counting");
                        }
                        if let Some(error) =
                            matches.with_error(|error| error.map(|message| message.text()))
                        {
                            return error;
                        }
                        matches.with(|found| match found {
                            None => nsh_core::t!("data.retention.counting"),
                            Some((0, _)) => nsh_core::t!("data.retention.matches_none"),
                            Some((count, true)) => {
                                nsh_core::t!("data.retention.matches_more", count = *count)
                            }
                            Some((count, false)) => {
                                nsh_core::t!("data.retention.matches", count = *count)
                            }
                        })
                    })
                },
            )),
        view()
            .flex_1()
            .gap_2()
            .child(when(
                move || issue.with(Option::is_some),
                move || {
                    ui::inline_error(move || {
                        issue.with(|issue| issue.as_ref().map(Message::text).unwrap_or_default())
                    })
                },
            ))
            .child(
                view()
                    .flex_row()
                    .justify_end()
                    .gap_2()
                    .child(
                        ui::button(Variant::Ghost, tr("common.cancel"))
                            .disabled(busy)
                            .on_press(dismiss),
                    )
                    .child(
                        ui::button(Variant::Primary, tr("data.retention.save"))
                            .disabled(move || busy() || ready.get().is_none())
                            .busy(saving)
                            .on_press(save),
                    ),
            ),
    )
}

/// The folders that have no rule yet.
fn folder_field(store: Store, mailbox: Signal<Option<MailboxId>>) -> impl IntoElement {
    let folders = computed(move || {
        let taken = store.retention().unwrap_or_default();
        let accounts = store.accounts();
        let several = accounts.len() > 1;
        accounts
            .iter()
            .flat_map(|account| {
                let mut folders = store.account_folders(account.id);
                folders.retain(|folder| {
                    folder.selectable && !taken.iter().any(|policy| policy.mailbox == folder.id)
                });
                folders.sort_unstable_by(|a, b| {
                    folder_sort_rank(a)
                        .cmp(&folder_sort_rank(b))
                        .then_with(|| a.path.cmp(&b.path))
                });
                folders
                    .iter()
                    .map(|folder| {
                        let name = folder_label(folder);
                        let label = if several {
                            format!("{name} ({})", account.address)
                        } else {
                            name
                        };
                        (folder.id, SharedString::from(label))
                    })
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>()
    });
    view()
        .gap_1()
        .child(ui::caption(tr("data.mail.folder")))
        .child(dynamic(move || {
            let trigger = ui::dropdown_field_trigger(
                move || {
                    folders.with(|folders| {
                        folders
                            .iter()
                            .find(|(id, _)| Some(*id) == mailbox.get())
                            .map_or_else(
                                || nsh_core::t!("data.retention.choose_folder").into(),
                                |(_, name)| name.clone(),
                            )
                    })
                },
                tr("data.mail.folder"),
                || true,
            );
            ui::menu(trigger, false).children(
                folders
                    .get()
                    .into_iter()
                    .map(|(id, name)| {
                        ui::check_menu_item(
                            move || name.to_string(),
                            move || mailbox.get() == Some(id),
                            move || mailbox.set(Some(id)),
                        )
                    })
                    .collect::<Vec<_>>(),
            )
        }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_count_not_known_yet_is_not_shown_as_none() {
        for action in [
            RetentionAction::Archive,
            RetentionAction::Trash,
            RetentionAction::Delete,
        ] {
            assert_eq!(effect_key(action, None), "data.retention.now_unknown");
            assert_eq!(effect_key(action, Some(0)), "data.retention.matches_none");
        }
    }
}
