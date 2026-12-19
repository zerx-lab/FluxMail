//! Message actions shared by the reader toolbar, the list's context menu and
//! a batch selection: tags, snooze and the "remind me if no reply" timer.

use std::rc::Rc;

use fluxmail_proto::{MessageId, MessageSummary};
use nsh_core::prelude::*;

use crate::{
    i18n::tr,
    pages::mail::labels::{LabelDialogs, TagRequest},
    store::{Message, Store},
    ui::{self, Icon},
};

/// The messages an action acts on, read when the menu opens.
pub(crate) type Targets = Rc<dyn Fn() -> Vec<MessageSummary>>;

type SnoozeOption = (&'static str, fn() -> Option<i64>);

/// The tags, snooze and reminder items for `targets` in a menu. The view
/// re-renders when the targets or the tags change.
pub(crate) fn menu(store: Store, targets: Targets) -> impl IntoElement {
    dynamic(move || {
        let targets = Rc::clone(&targets);
        Some(view().children(items(store, targets)).into_element())
    })
}

fn items(store: Store, targets: Targets) -> Vec<AnyElement> {
    let dialogs = LabelDialogs::ensure();
    let mut rows: Vec<AnyElement> = Vec::new();

    let tag_targets = Rc::clone(&targets);
    rows.push(
        ui::submenu(
            Some(Icon::Tag),
            move || nsh_core::t!("mail.action.tags"),
            move || tag_items(store, Rc::clone(&tag_targets)),
        )
        .into_element(),
    );

    let snooze_targets = Rc::clone(&targets);
    rows.push(
        ui::submenu(
            Some(Icon::Clock),
            move || nsh_core::t!("mail.action.snooze"),
            move || snooze_items(store, Rc::clone(&snooze_targets)),
        )
        .into_element(),
    );

    let list = targets();
    let all_sent = !list.is_empty() && list.iter().all(|message| is_sent(store, message));
    let any_reminder = list
        .iter()
        .any(|message| store.reply_reminder(message.id).is_some());
    if any_reminder || all_sent {
        let reminder_targets = Rc::clone(&targets);
        rows.push(
            ui::submenu(
                Some(Icon::Bell),
                move || nsh_core::t!("mail.action.remind"),
                move || reminder_items(store, Rc::clone(&reminder_targets)),
            )
            .into_element(),
        );
    }

    let create_targets = targets;
    rows.push(
        ui::menu_item(Some(Icon::Plus), tr("mail.action.new_tag"), move || {
            let messages = create_targets();
            dialogs.open_tag(TagRequest::Create);
            store.set_pending_tag_messages(messages);
        })
        .into_element(),
    );
    rows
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
    rows.push(ui::menu_separator().into_element());
    let dialogs = LabelDialogs::ensure();
    rows.push(
        ui::menu_item(Some(Icon::Plus), tr("mail.action.new_tag"), move || {
            let messages = targets();
            dialogs.open_tag(TagRequest::Create);
            store.set_pending_tag_messages(messages);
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
    let options: [SnoozeOption; 3] = [
        ("mail.action.later_today", ui::snooze_later_today),
        ("mail.action.tomorrow_morning", ui::snooze_tomorrow_morning),
        ("mail.action.next_week", ui::snooze_next_week),
    ];
    for (label, when) in options {
        let ids = ids.clone();
        rows.push(
            ui::menu_item(None, tr(label), move || {
                let Some(until) = when() else {
                    store.report("notifications.message_action", Message::MailOperation);
                    return;
                };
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
