//! Message actions shared by the reader toolbar, the list's context menu and
//! a batch selection: tags, snooze and the "remind me if no reply" timer.

use std::{future::Future, rc::Rc};

use fluxmail_proto::{MessageId, MessageSummary, sender_key};
use nsh_core::prelude::*;

use crate::{
    commands::TriageAction,
    i18n::tr,
    pages::mail::labels::LabelDialogs,
    store::{
        Message, Store,
        triage::{senders_of, threads_of},
    },
    ui::{self, Icon},
};

/// The messages an action acts on, read when the menu opens.
pub(crate) type Targets = Rc<dyn Fn() -> Vec<MessageSummary>>;

/// The locale key naming `action` as it applies to `messages`; `None` while
/// it does not (tracked). Junk and the review of strangers are the list's.
pub(crate) fn triage_label(
    store: Store,
    action: TriageAction,
    messages: &[MessageSummary],
) -> Option<&'static str> {
    if messages.is_empty() {
        return None;
    }
    match action {
        TriageAction::Pin => Some(if messages.iter().all(|message| message.pinned) {
            "triage.unpin"
        } else {
            "triage.pin"
        }),
        TriageAction::Aside => Some(if messages.iter().all(|message| message.set_aside) {
            "triage.aside.back"
        } else {
            "triage.aside"
        }),
        TriageAction::Mute => Some(if messages.iter().all(|message| message.muted) {
            "triage.unmute"
        } else {
            "triage.mute"
        }),
        TriageAction::Block => {
            let policies = store.sender_policies();
            let accounts = store.accounts();
            senders_of(messages)
                .iter()
                .any(|sender| {
                    policies.blocked.binary_search(sender).is_err()
                        && !accounts
                            .iter()
                            .any(|account| sender_key(account.address.as_str()) == *sender)
                })
                .then_some("triage.block")
        }
        TriageAction::Junk | TriageAction::Review => None,
    }
}

/// Runs `action` on `messages` as [`triage_label`] names it: pins, sets
/// aside and mutes at once with an Undo, or asks about blocking.
pub(crate) fn run_triage(store: Store, action: TriageAction, messages: &[MessageSummary]) {
    // Only what changes is sent, so Undo leaves alone what was so before.
    let ids = |has: fn(&MessageSummary) -> bool, on: bool| -> Vec<MessageId> {
        messages
            .iter()
            .filter(|message| has(message) != on)
            .map(|message| message.id)
            .collect()
    };
    let counted = |one: &'static str, many: &'static str, count: usize| {
        if count == 1 {
            nsh_core::t!(one)
        } else {
            nsh_core::t!(many, count = count)
        }
    };
    match action {
        TriageAction::Pin => {
            let on = !messages.iter().all(|message| message.pinned);
            let ids = ids(|message| message.pinned, on);
            let text = if on {
                counted("triage.pin.done", "triage.pin.done_many", ids.len())
            } else {
                counted("triage.unpin.done", "triage.unpin.done_many", ids.len())
            };
            with_undo(store, text, on, move |on| store.set_pinned(ids.clone(), on));
        }
        TriageAction::Aside => {
            let on = !messages.iter().all(|message| message.set_aside);
            let ids = ids(|message| message.set_aside, on);
            let text = if on {
                counted("triage.aside.done", "triage.aside.done_many", ids.len())
            } else {
                counted(
                    "triage.aside.back_done",
                    "triage.aside.back_done_many",
                    ids.len(),
                )
            };
            with_undo(store, text, on, move |on| store.set_aside(ids.clone(), on));
        }
        TriageAction::Mute => {
            let on = !messages.iter().all(|message| message.muted);
            let changed: Vec<MessageSummary> = messages
                .iter()
                .filter(|message| message.muted != on)
                .cloned()
                .collect();
            let threads = threads_of(&changed);
            let text = if on {
                counted("triage.mute.done", "triage.mute.done_many", threads.len())
            } else {
                counted(
                    "triage.unmute.done",
                    "triage.unmute.done_many",
                    threads.len(),
                )
            };
            with_undo(store, text, on, move |on| {
                store.mute_threads(threads.clone(), on)
            });
        }
        TriageAction::Block => store.ask_block(senders_of(messages)),
        TriageAction::Junk | TriageAction::Review => {}
    }
}

/// Sends what `change` makes of `on`, and offers the opposite as Undo.
fn with_undo<F>(store: Store, text: String, on: bool, change: impl Fn(bool) -> F + 'static)
where
    F: Future<Output = Result<(), Message>> + 'static,
{
    let forward = change(on);
    store.run_operation(async move {
        match forward.await {
            Ok(()) => store.notifications().offer_undo(text, move || {
                let back = change(!on);
                store.run_operation(async move {
                    if let Err(error) = back.await {
                        store.report("notifications.message_action", error);
                    }
                });
            }),
            Err(error) => store.report("notifications.message_action", error),
        }
    });
}

/// One triage action of a menu, named as it applies to `targets`.
fn triage_item(
    store: Store,
    targets: &Targets,
    glyph: Icon,
    action: TriageAction,
) -> impl IntoElement + use<> {
    let named = Rc::clone(targets);
    let able = Rc::clone(targets);
    let acted = Rc::clone(targets);
    ui::menu_item(
        Some(glyph),
        move || {
            nsh_core::t!(triage_label(store, action, &named()).unwrap_or_else(|| action.label()))
        },
        move || run_triage(store, action, &untracked(|| acted())),
    )
    .disabled(move || triage_label(store, action, &able()).is_none())
}

/// Blocks the senders of `targets`, after asking.
pub(crate) fn block_item(store: Store, targets: &Targets) -> impl IntoElement + use<> {
    triage_item(store, targets, Icon::Ban, TriageAction::Block)
}

/// Moves messages between Outlook's Focused and Other; only while every
/// target's account sorts its mail so.
fn focused_item(store: Store, targets: &Targets) -> impl IntoElement {
    let offered = Rc::clone(targets);
    let targets = Rc::clone(targets);
    when(
        move || {
            let messages = offered();
            !messages.is_empty() && messages.iter().all(|message| message.focused.is_some())
        },
        move || {
            let named = Rc::clone(&targets);
            let acted = Rc::clone(&targets);
            let focuses =
                |messages: &[MessageSummary]| !messages.iter().all(|m| m.focused == Some(true));
            ui::menu_item(
                Some(Icon::Inbox),
                move || {
                    nsh_core::t!(if focuses(&named()) {
                        "triage.focused"
                    } else {
                        "triage.other"
                    })
                },
                move || {
                    let messages = untracked(|| acted());
                    let focused = focuses(&messages);
                    let ids = messages.iter().map(|message| message.id).collect();
                    store.run_operation(async move {
                        if let Err(error) = store.set_focused(ids, focused).await {
                            store.report("notifications.message_action", error);
                        }
                    });
                },
            )
        },
    )
}

/// The tags, snooze and reminder items for `targets` in a menu. The rows
/// stay as the messages change (one is marked read, a sync ends), so an
/// open submenu stays open; what a submenu lists follows the messages.
pub(crate) fn menu(store: Store, targets: Targets) -> impl IntoElement {
    let dialogs = LabelDialogs::ensure();
    let record_targets = Rc::clone(&targets);
    let tag_targets = Rc::clone(&targets);
    let snooze_targets = Rc::clone(&targets);
    let offer_targets = Rc::clone(&targets);
    let reminder_targets = Rc::clone(&targets);
    let offers_reminder = move || {
        let list = offer_targets();
        list.iter()
            .any(|message| store.reply_reminder(message.id).is_some())
            || (!list.is_empty() && list.iter().all(|message| is_sent(store, message)))
    };
    view()
        .child(triage_item(store, &targets, Icon::Pin, TriageAction::Pin))
        .child(triage_item(
            store,
            &targets,
            Icon::Layers,
            TriageAction::Aside,
        ))
        .child(triage_item(
            store,
            &targets,
            Icon::BellOff,
            TriageAction::Mute,
        ))
        .child(focused_item(store, &targets))
        .child(ui::menu_separator())
        .child(super::workflows::menu(store, Rc::clone(&targets)))
        .child(super::offline::selection_item(Rc::clone(&targets)))
        .child(super::calendar::from_mail().map(|create| {
            let single = Rc::clone(&targets);
            let selected = Rc::clone(&targets);
            when(
                move || single().len() == 1,
                move || {
                    let selected = Rc::clone(&selected);
                    ui::menu_item(Some(Icon::Calendar), tr("calendar.from_mail"), move || {
                        if let [message] = selected().as_slice() {
                            create(message.id, message.subject.clone());
                        }
                    })
                },
            )
        }))
        .child(super::records::actions(record_targets))
        .child(ui::menu_separator())
        .child(ui::submenu(
            Some(Icon::Tag),
            move || nsh_core::t!("mail.action.tags"),
            move || tag_items(store, Rc::clone(&tag_targets)),
        ))
        .child(ui::submenu(
            Some(Icon::Clock),
            move || nsh_core::t!("mail.action.snooze"),
            move || snooze_items(store, Rc::clone(&snooze_targets)),
        ))
        .child(when(offers_reminder, move || {
            let targets = Rc::clone(&reminder_targets);
            ui::submenu(
                Some(Icon::Bell),
                move || nsh_core::t!("mail.action.remind"),
                move || reminder_items(store, Rc::clone(&targets)),
            )
        }))
        .child(ui::menu_item(
            Some(Icon::Plus),
            tr("mail.action.new_tag"),
            move || dialogs.open_new_tag(ids_of(&targets())),
        ))
}

fn ids_of(messages: &[MessageSummary]) -> Vec<MessageId> {
    messages.iter().map(|message| message.id).collect()
}

fn tag_items(store: Store, targets: Targets) -> Vec<AnyElement> {
    let list = targets();
    let displayed: Vec<fluxmail_proto::Tag> = if list.is_empty() {
        Vec::new()
    } else {
        let mut shown: Vec<fluxmail_proto::Tag> = Vec::new();
        for message in &list {
            for tag in store.message_tags(message) {
                if !shown.iter().any(|known| known.id == tag.id) {
                    shown.push(tag);
                }
            }
        }
        shown
    };
    let ids: Vec<MessageId> = list.iter().map(|message| message.id).collect();
    let mut rows: Vec<AnyElement> = store
        .tags()
        .into_iter()
        .map(|tag| {
            let id = tag.id;
            let checked: Rc<dyn Fn() -> bool> = {
                let displayed = displayed.clone();
                Rc::new(move || displayed.iter().any(|shown| shown.id == id))
            };
            let is_checked = Rc::clone(&checked);
            let derive_checked = Rc::clone(&checked);
            let ids = ids.clone();
            ui::check_menu_item(
                move || tag.name.clone(),
                move || is_checked(),
                move || {
                    let (add, remove) = if derive_checked() {
                        (Vec::new(), vec![id])
                    } else {
                        (vec![id], Vec::new())
                    };
                    let ids = ids.clone();
                    store.run_operation(async move {
                        if let Err(error) = store.set_tags(ids.clone(), add, remove).await {
                            store.report("notifications.tags", error);
                        }
                    });
                },
            )
            .into_element()
        })
        .collect();
    if !rows.is_empty() {
        rows.push(ui::menu_separator().into_element());
    }
    let dialogs = LabelDialogs::ensure();
    rows.push(
        ui::menu_item(Some(Icon::Plus), tr("mail.action.new_tag"), move || {
            dialogs.open_new_tag(ids_of(&targets()));
        })
        .into_element(),
    );
    rows
}

fn snooze_items(store: Store, targets: Targets) -> Vec<AnyElement> {
    let list = targets();
    let ids: Vec<MessageId> = list.iter().map(|message| message.id).collect();
    let snoozed = !list.is_empty() && list.iter().all(|message| message.snoozed_until.is_some());
    let mut rows: Vec<AnyElement> = Vec::new();
    let options = [
        ("mail.action.later_today", ui::snooze_later_today()),
        (
            "mail.action.tomorrow_morning",
            ui::snooze_tomorrow_morning(),
        ),
        ("mail.action.next_week", ui::snooze_next_week()),
    ];
    for (label, until) in options {
        let Some(until) = until else {
            continue;
        };
        let ids = ids.clone();
        rows.push(
            ui::menu_item(None, tr(label), move || {
                let ids = ids.clone();
                store.run_operation(async move {
                    if let Err(error) = store.snooze(ids, Some(until)).await {
                        store.report("notifications.message_action", error);
                    }
                });
            })
            .into_element(),
        );
    }
    if snoozed {
        rows.push(ui::menu_separator().into_element());
        rows.push(
            ui::menu_item(Some(Icon::Clock), tr("mail.action.unsnooze"), move || {
                let ids = ids.clone();
                store.run_operation(async move {
                    if let Err(error) = store.snooze(ids, None).await {
                        store.report("notifications.message_action", error);
                    }
                });
            })
            .into_element(),
        );
    }
    rows
}

fn reminder_items(store: Store, targets: Targets) -> Vec<AnyElement> {
    let list = targets();
    let all_sent = !list.is_empty() && list.iter().all(|message| is_sent(store, message));
    let cancel_ids: Vec<MessageId> = list
        .iter()
        .filter(|message| store.reply_reminder(message.id).is_some())
        .map(|message| message.id)
        .collect();
    let ids: Vec<MessageId> = list.iter().map(|message| message.id).collect();
    let mut rows: Vec<AnyElement> = Vec::new();
    if all_sent {
        for days in [1_u32, 3, 7] {
            let ids = ids.clone();
            rows.push(
                ui::menu_item(None, tr(reminder_label(days)), move || {
                    let Some(due) = ui::reminder_due(days) else {
                        store.report("notifications.message_action", Message::MailOperation);
                        return;
                    };
                    let ids = ids.clone();
                    store.run_operation(async move {
                        for id in ids {
                            if let Err(error) = store.set_reply_reminder(id, due).await {
                                store.report("notifications.message_action", error);
                            }
                        }
                    });
                })
                .into_element(),
            );
        }
    }
    if !cancel_ids.is_empty() {
        if all_sent {
            rows.push(ui::menu_separator().into_element());
        }
        let cancel_ids = cancel_ids.clone();
        rows.push(
            ui::menu_item(
                Some(Icon::Bell),
                tr("mail.action.remind_cancel"),
                move || {
                    let ids = cancel_ids.clone();
                    store.run_operation(async move {
                        for id in ids {
                            if let Err(error) = store.cancel_reply_reminder(id).await {
                                store.report("notifications.message_action", error);
                            }
                        }
                    });
                },
            )
            .into_element(),
        );
    }
    rows
}

fn reminder_label(days: u32) -> &'static str {
    match days {
        1 => "mail.action.remind_1",
        3 => "mail.action.remind_3",
        _ => "mail.action.remind_7",
    }
}

fn is_sent(store: Store, message: &MessageSummary) -> bool {
    store
        .managed_folder(message.mailbox)
        .is_some_and(|folder| folder.role == fluxmail_proto::MailboxRole::Sent)
}
