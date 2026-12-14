use std::{
    collections::{BTreeMap, HashSet},
    rc::Rc,
};

use fluxmail_proto::{
    Account, AccountId, Command, FlagChange, Mailbox, MailboxId, MailboxRole, MessageId,
    MessageSummary,
};
use nsh_core::prelude::*;

use super::MailList;
use crate::{
    i18n::tr,
    nav::{Nav, Tab, folder_display_name, folder_sort_rank},
    store::{Message, Store},
    ui::{self, ButtonSize, Icon, Variant},
};

#[derive(Clone, Copy)]
pub(super) struct Selection {
    pub(super) active: Signal<bool>,
    pub(super) busy: Signal<bool>,
    ids: Signal<HashSet<MessageId>>,
    picker: Signal<Option<bool>>,
}

impl Selection {
    pub(super) fn new() -> Self {
        Self {
            active: signal(false),
            busy: signal(false),
            ids: signal(HashSet::new()),
            picker: signal(None),
        }
    }

    pub(super) fn clear(self) {
        batch(|| {
            self.active.set(false);
            self.ids.set(HashSet::new());
            self.picker.set(None);
        });
    }

    pub(super) fn contains(self, id: MessageId) -> bool {
        self.ids.with(|ids| ids.contains(&id))
    }

    pub(super) fn toggle(self, id: MessageId) {
        if self.active.get_untracked() && !self.busy.get_untracked() {
            self.ids.update(|ids| {
                if !ids.remove(&id) {
                    ids.insert(id);
                }
            });
        }
    }
}

#[derive(Clone, Copy)]
enum Action {
    Seen(bool),
    Star(bool),
    Move(MailboxId),
    Copy(MailboxId),
    Archive,
    Delete,
    Junk(bool),
}

#[derive(Default, PartialEq)]
struct Plan {
    commands: Vec<Command>,
    permanent: usize,
}

impl Plan {
    fn one(command: Command) -> Self {
        Self {
            commands: vec![command],
            permanent: 0,
        }
    }
}

#[derive(Clone, Default, PartialEq)]
struct Actions {
    messages: Vec<Rc<MessageSummary>>,
    mailboxes: Vec<Mailbox>,
    accounts: Vec<Account>,
}

impl Actions {
    fn plan(&self, action: Action) -> Option<Plan> {
        if self.messages.is_empty() {
            return None;
        }
        let ids = || self.messages.iter().map(|message| message.id).collect();
        let has_flags = || {
            self.messages.iter().all(|message| {
                self.source(message)
                    .is_some_and(|folder| folder.rights.is_none_or(|rights| rights.write))
            })
        };
        let configured = || {
            self.messages
                .iter()
                .all(|message| self.configured(message.account))
        };
        match action {
            Action::Seen(seen)
                if self.messages.iter().any(|m| m.flags.seen != seen) && has_flags() =>
            {
                Some(Plan::one(Command::SetFlags {
                    messages: ids(),
                    change: FlagChange {
                        seen: Some(seen),
                        ..FlagChange::default()
                    },
                }))
            }
            Action::Star(flagged)
                if self.messages.iter().any(|m| m.flags.flagged != flagged) && has_flags() =>
            {
                Some(Plan::one(Command::SetFlags {
                    messages: ids(),
                    change: FlagChange {
                        flagged: Some(flagged),
                        ..FlagChange::default()
                    },
                }))
            }
            Action::Move(to) | Action::Copy(to) if configured() => {
                let moving = matches!(action, Action::Move(_));
                let target = self.mailboxes.iter().find(|target| target.id == to)?;
                (self.configured(target.account) && self.can_file(target, moving)).then(|| {
                    Plan::one(if moving {
                        Command::MoveMessages {
                            messages: ids(),
                            to,
                        }
                    } else {
                        Command::CopyMessages {
                            messages: ids(),
                            to,
                        }
                    })
                })
            }
            Action::Archive if configured() => self.archive(),
            Action::Delete if configured() => self.delete(),
            Action::Junk(junk) if configured() && self.can_mark_junk(junk) => {
                Some(Plan::one(Command::MarkJunk {
                    messages: ids(),
                    junk,
                }))
            }
            _ => None,
        }
    }

    fn source(&self, message: &MessageSummary) -> Option<&Mailbox> {
        self.mailboxes
            .iter()
            .find(|folder| folder.id == message.mailbox && folder.selectable)
    }

    fn role(&self, account: AccountId, role: MailboxRole) -> Option<&Mailbox> {
        self.mailboxes
            .iter()
            .find(|folder| folder.account == account && folder.role == role && folder.selectable)
    }

    fn can_file(&self, target: &Mailbox, moving: bool) -> bool {
        can_insert(target)
            && self.messages.iter().all(|message| {
                self.source(message).is_some_and(|source| {
                    source.id != target.id
                        && source
                            .rights
                            .is_none_or(|rights| rights.read && (!moving || rights.delete))
                })
            })
    }

    fn configured(&self, id: AccountId) -> bool {
        self.accounts
            .iter()
            .any(|account| account.id == id && account.settings.is_some())
    }

    fn targets(&self, moving: bool) -> impl Iterator<Item = &Mailbox> {
        let configured = !self.messages.is_empty()
            && self
                .messages
                .iter()
                .all(|message| self.configured(message.account));
        self.mailboxes.iter().filter(move |folder| {
            configured && self.configured(folder.account) && self.can_file(folder, moving)
        })
    }

    fn archive(&self) -> Option<Plan> {
        let mut moves = BTreeMap::<MailboxId, Vec<MessageId>>::new();
        for message in &self.messages {
            let from = self.source(message)?;
            if from.role == MailboxRole::Archive {
                continue;
            }
            let to = self
                .role(message.account, MailboxRole::Archive)
                .or_else(|| self.role(message.account, MailboxRole::All))?;
            if to.id != from.id {
                move_message(&mut moves, from, to, message.id)?;
            }
        }
        (!moves.is_empty()).then(|| Plan {
            commands: move_commands(moves),
            permanent: 0,
        })
    }

    fn delete(&self) -> Option<Plan> {
        let mut moves = BTreeMap::<MailboxId, Vec<MessageId>>::new();
        let mut erase = Vec::new();
        for message in &self.messages {
            let from = self.source(message)?;
            if from.role == MailboxRole::Trash {
                if !from.rights.is_none_or(|rights| rights.delete) {
                    return None;
                }
                erase.push(message.id);
            } else {
                let to = self.role(message.account, MailboxRole::Trash)?;
                move_message(&mut moves, from, to, message.id)?;
            }
        }
        let permanent = erase.len();
        let mut commands = move_commands(moves);
        if permanent > 0 {
            commands.push(Command::DeleteMessages {
                messages: erase,
                permanently: true,
            });
        }
        Some(Plan {
            commands,
            permanent,
        })
    }

    fn can_mark_junk(&self, junk: bool) -> bool {
        let role = if junk {
            MailboxRole::Junk
        } else {
            MailboxRole::Inbox
        };
        self.messages.iter().all(|message| {
            let Some(from) = self.source(message) else {
                return false;
            };
            let Some(to) = self.role(message.account, role) else {
                return false;
            };
            (junk || from.role == MailboxRole::Junk)
                && from.rights.is_none_or(|rights| {
                    rights.write && (from.id == to.id || (rights.read && rights.delete))
                })
                && (from.id == to.id || can_insert(to))
        })
    }
}

fn can_insert(folder: &Mailbox) -> bool {
    folder.selectable && folder.rights.is_none_or(|rights| rights.insert)
}

fn move_message(
    moves: &mut BTreeMap<MailboxId, Vec<MessageId>>,
    from: &Mailbox,
    to: &Mailbox,
    id: MessageId,
) -> Option<()> {
    if !can_insert(to)
        || !from
            .rights
            .is_none_or(|rights| rights.read && rights.delete)
    {
        return None;
    }
    moves.entry(to.id).or_default().push(id);
    Some(())
}

fn move_commands(moves: BTreeMap<MailboxId, Vec<MessageId>>) -> Vec<Command> {
    moves
        .into_iter()
        .map(|(to, messages)| Command::MoveMessages { messages, to })
        .collect()
}

fn selected_actions(store: Store, list: MailList) -> Actions {
    let messages: Vec<_> = list.batch.ids.with(|ids| {
        if ids.is_empty() {
            return Vec::new();
        }
        list.visible.with(|rows| {
            rows.iter()
                .filter(|row| ids.contains(&row.id))
                .cloned()
                .collect()
        })
    });
    let (mailboxes, accounts) = if messages.is_empty() {
        (Vec::new(), Vec::new())
    } else {
        (store.mailboxes(), store.accounts())
    };
    Actions {
        messages,
        mailboxes,
        accounts,
    }
}

pub(super) fn controls(store: Store, nav: Nav, list: MailList) -> impl IntoElement {
    let selection = list.batch;
    let outcome = Owner::current();
    let actions = computed(move || selected_actions(store, list));
    let count = computed(move || actions.with(|actions| actions.messages.len()));
    let visible_count = computed(move || list.visible.with(Vec::len));
    let picker = selection.picker;
    let set_all = move || {
        if selection.busy.get_untracked() || visible_count.get_untracked() == 0 {
            return;
        }
        if count.get_untracked() == visible_count.get_untracked() {
            selection.ids.set(HashSet::new());
        } else {
            selection.ids.set(
                list.visible
                    .with_untracked(|rows| rows.iter().map(|row| row.id).collect()),
            );
        }
    };
    let start = move |action| {
        if !selection.active.get_untracked() || selection.busy.get_untracked() {
            return;
        }
        let Some(plan) = actions.with_untracked(|actions| actions.plan(action)) else {
            return;
        };
        selection.busy.set(true);
        store.run_operation(async move {
            let result = async {
                if plan.permanent > 0 {
                    let confirmed = ui::confirm_destructive(
                        nsh_core::t!("mail.batch.delete_title", count = plan.permanent),
                        "mail.batch.delete_consequence",
                        "mail.reader.delete",
                    )
                    .await?;
                    if !confirmed || !outcome.is_live() || !selection.active.get_untracked() {
                        return Ok(false);
                    }
                    // Folder or selection may change while the alert is open.
                    if !actions
                        .with_untracked(|current| current.plan(action).as_ref() == Some(&plan))
                    {
                        return Err(Message::MailOperation);
                    }
                }
                store.run_mail_batch(plan.commands).await?;
                Ok(true)
            }
            .await;
            if let Err(error) = &result {
                store.report("notifications.message_action", error.clone());
            }
            if outcome.is_live() {
                batch(|| {
                    selection.busy.set(false);
                    if matches!(result, Ok(true)) {
                        selection.clear();
                    }
                });
            }
        });
    };
    let destinations = move |moving| {
        actions.with(|actions| {
            let mut folders: Vec<&Mailbox> = actions.targets(moving).collect();
            folders.sort_unstable_by(|left, right| {
                folder_sort_rank(left)
                    .cmp(&folder_sort_rank(right))
                    .then_with(|| left.path.cmp(&right.path))
                    .then_with(|| left.id.cmp(&right.id))
            });
            folders
                .into_iter()
                .map(|folder| ui::PaletteItem {
                    id: folder.id.get().to_string(),
                    label: folder_display_name(folder),
                    group: actions
                        .accounts
                        .iter()
                        .find(|account| account.id == folder.account)
                        .map_or_else(String::new, |account| account.label().to_owned()),
                    shortcut: None,
                    checked: false,
                })
                .collect::<Vec<_>>()
        })
    };
    let delete_permanently = computed(move || {
        actions.with(|actions| actions.delete().is_some_and(|plan| plan.permanent > 0))
    });
    view()
        .px_4()
        .pb_2()
        .child(
            when(selection.active, move || {
                use nsh_core::{
                    element::{KeyOptions, on_key_with},
                    keymap::When,
                };
                let hotkey = KeyOptions {
                    when: When::NotEditing,
                    ..KeyOptions::default()
                };
                on_key_with("mod+a", hotkey, move |_| {
                    if nav.active() == Tab::Mail
                        && picker.get_untracked().is_none()
                        && !selection.busy.get_untracked()
                    {
                        selection.ids.set(
                            list.visible
                                .with_untracked(|rows| rows.iter().map(|row| row.id).collect()),
                        );
                    }
                });
                on_key_with("escape", hotkey, move |_| {
                    if nav.active() == Tab::Mail
                        && picker.get_untracked().is_none()
                        && !selection.busy.get_untracked()
                    {
                        selection.clear();
                    }
                });
                let command = move |glyph, label, action| {
                    ui::menu_item(Some(glyph), tr(label), move || start(action)).disabled(
                        move || {
                            selection.busy.get()
                                || actions.with(|actions| actions.plan(action).is_none())
                        },
                    )
                };
                let browse = move |glyph, label, moving| {
                    ui::menu_item(Some(glyph), tr(label), move || picker.set(Some(moving)))
                        .disabled(move || {
                            selection.busy.get()
                                || actions.with(|actions| actions.targets(moving).next().is_none())
                        })
                };
                view()
                    .flex_row()
                    .items_center()
                    .flex_wrap()
                    .gap_1()
                    .child(
                        ui::sized_button(Variant::Ghost, ButtonSize::Sm, move || {
                            nsh_core::t!(if count.get() > 0 && count.get() == visible_count.get() {
                                "mail.batch.clear"
                            } else {
                                "mail.batch.select_all"
                            })
                        })
                        .disabled(move || selection.busy.get() || visible_count.get() == 0)
                        .on_press(set_all),
                    )
                    .child(ui::caption(move || {
                        if selection.busy.get() {
                            nsh_core::t!("mail.batch.working")
                        } else {
                            nsh_core::t!("mail.batch.count", count = count.get())
                        }
                    }))
                    .child(when(
                        move || count.get() > 0 && !selection.busy.get(),
                        move || {
                            ui::trailing_menu(ui::menu_trigger(
                                ButtonSize::Sm,
                                Icon::More,
                                tr("mail.batch.actions"),
                            ))
                            .child(command(
                                Icon::MailOpen,
                                "mail.reader.mark_read",
                                Action::Seen(true),
                            ))
                            .child(command(
                                Icon::Mail,
                                "mail.reader.mark_unread",
                                Action::Seen(false),
                            ))
                            .child(command(Icon::Star, "mail.reader.star", Action::Star(true)))
                            .child(command(
                                Icon::StarFilled,
                                "mail.reader.unstar",
                                Action::Star(false),
                            ))
                            .child(ui::menu_separator())
                            .child(browse(Icon::MoveTo, "mail.reader.move", true))
                            .child(browse(Icon::Copy, "mail.batch.copy", false))
                            .child(command(
                                Icon::Archive,
                                "mail.reader.archive",
                                Action::Archive,
                            ))
                            .child(command(
                                Icon::Junk,
                                "mail.reader.mark_junk",
                                Action::Junk(true),
                            ))
                            .child(command(
                                Icon::Inbox,
                                "mail.reader.not_junk",
                                Action::Junk(false),
                            ))
                            .child(
                                when(delete_permanently, move || {
                                    ui::danger_menu_item(
                                        Some(Icon::Trash),
                                        tr("mail.batch.delete"),
                                        move || start(Action::Delete),
                                    )
                                })
                                .otherwise(move || {
                                    command(Icon::Trash, "mail.reader.trash", Action::Delete)
                                }),
                            )
                        },
                    ))
                    .child(
                        ui::sized_button(Variant::Ghost, ButtonSize::Sm, tr("mail.batch.done"))
                            .disabled(selection.busy)
                            .on_press(move || selection.clear()),
                    )
            })
            .otherwise(move || {
                ui::sized_button(Variant::Ghost, ButtonSize::Sm, tr("mail.batch.select"))
                    .self_start()
                    .disabled(move || visible_count.get() == 0 || selection.busy.get())
                    .on_press(move || selection.active.set(true))
            }),
        )
        .child(dynamic(move || {
            picker
                .get()
                .filter(|_| selection.active.get())
                .map(|moving| {
                    let title = if moving {
                        "mail.reader.move_title"
                    } else {
                        "mail.batch.copy_title"
                    };
                    ui::palette(
                        tr(title),
                        tr("mail.reader.find_folder"),
                        tr("mail.reader.no_folders"),
                        move || destinations(moving),
                        move |id| {
                            picker.set(None);
                            if let Ok(id) = id.parse() {
                                let id = MailboxId::new(id);
                                start(if moving {
                                    Action::Move(id)
                                } else {
                                    Action::Copy(id)
                                });
                            }
                        },
                        move || picker.set(None),
                    )
                })
        }))
}
