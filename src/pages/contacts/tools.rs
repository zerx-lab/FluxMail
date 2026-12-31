//! Secondary actions for the contacts workspace.

mod groups;
mod review;
mod roster;
mod vcard;

pub(super) use groups::{SelectedAddresses, group_from_selection, selected_addresses};
pub(super) use vcard::{export_vcard, native_save_dialog};

use fluxmail_proto::{AccountId, ContactGroup, ContactId, ContactScope, Correspondent};
use nsh_core::prelude::*;

use crate::{
    i18n::tr,
    nav::{Nav, ensure_nav},
    store::{Message, Store, use_store},
    ui::{self, ButtonSize, Icon, ModalPlacement, Variant},
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tool {
    NewGroup(Option<AccountId>),
    RenameGroup(ContactId),
    DeleteGroup(ContactId),
    AddMember(ContactId),
    RemoveMember(ContactId, ContactId),
    WriteGroup(ContactId),
    ReviewGroup(ContactId),
    Import,
    Roster,
    Export(Option<ContactId>),
    Sync(Option<AccountId>),
    Forgotten,
}

/// What the addresses of several contacts are for.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Purpose {
    Write,
    Copy,
}

/// Copy the reviewed email addresses without creating a draft.
pub(super) fn copy_addresses(store: Store, people: Vec<Correspondent>) {
    let text = people
        .iter()
        .map(|person| person.address.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    store.run_operation(async move {
        if set_clipboard_text(text).await == ClipboardWrite::Failed {
            store.report(
                "book.batch.copy",
                Message::Label("contacts.tools.clipboard_failure"),
            );
        } else {
            store.notifications().done(nsh_core::t!("common.copied"));
        }
    });
}

/// Review ambiguous, repeated, missing or changed addresses before use.
pub(super) fn choose_addresses(
    store: Store,
    nav: Nav,
    purpose: Purpose,
    ids: Vec<ContactId>,
    changed: bool,
    close: impl Fn() + Copy + 'static,
) -> impl IntoElement {
    groups::preview(
        store,
        nav,
        groups::Audience::People { ids, changed },
        purpose,
        close,
    )
}

/// The header's More menu and the dialogs opened from it.
pub(super) fn tools(
    groups: ReadSignal<Vec<ContactGroup>>,
    selected: ReadSignal<Option<ContactId>>,
    scope: ReadSignal<ContactScope>,
) -> impl IntoElement {
    let store = use_store();
    let nav = ensure_nav();
    let current_group = computed(move || {
        scope.with(|scope| match scope {
            ContactScope::Group(id) => groups.with(|groups| {
                groups
                    .iter()
                    .find(|group| group.id == *id)
                    .map(|group| group.id)
            }),
            _ => None,
        })
    });
    let account = move || {
        scope.with(|scope| match scope {
            ContactScope::Account(id) => Some(*id),
            _ => None,
        })
    };
    let group_account = move || {
        current_group.get().and_then(|id| {
            groups.with(|groups| {
                groups
                    .iter()
                    .find(|group| group.id == id)
                    .and_then(|group| group.source.as_ref().map(|source| source.account))
            })
        })
    };
    let selected_saved = resource(
        move || {
            if groups.with(Vec::is_empty) {
                return None;
            }
            selected.get().map(|id| (id, store.contacts_revision()))
        },
        move |(id, _), _| async move { store.group_member_candidate(id).await },
    );
    let add_member = move || {
        selected.get().filter(|contact| {
            selected_saved.with(|person| {
                person.is_some_and(|person| {
                    person.id == *contact
                        && groups.with(|groups| {
                            groups
                                .iter()
                                .any(|g| crate::store::can_join_group(person, g))
                        })
                })
            })
        })
    };
    let remove_member = move || {
        current_group
            .get()
            .zip(selected.get())
            .filter(|(id, contact)| {
                groups.with(|groups| {
                    groups
                        .iter()
                        .any(|group| group.id == *id && group.members.contains(contact))
                })
            })
    };
    let pending = stored(None::<Tool>);
    let active = signal(None::<Tool>);
    let operation = Operation::new(store);
    let close = move || active.set(None);
    let entry = move |icon, label, tool| {
        ui::menu_item(Some(icon), tr(label), move || {
            pending.replace(Some(tool));
        })
        .disabled(move || {
            operation.busy.get()
                || (matches!(tool, Tool::WriteGroup(_)) && !store.has_sending_account())
        })
    };
    let menu = ui::trailing_menu(ui::menu_trigger(
        ButtonSize::Sm,
        Icon::More,
        tr("contacts.tools.more"),
    ))
    .on_close(move || match pending.replace(None) {
        Some(Tool::RemoveMember(group, contact)) => operation.run(
            "contacts.tools.group_failure",
            store.set_contact_group_member(group, contact, false),
            |()| {},
        ),
        Some(Tool::DeleteGroup(group)) => {
            let target = groups.with_untracked(|groups| {
                groups
                    .iter()
                    .find(|value| value.id == group)
                    .map(|value| (value.name.clone(), value.source.is_some()))
            });
            if let Some((name, synced)) = target {
                groups::confirm_delete(store, operation, group, name, synced);
            } else {
                store.report("contacts.tools.group_failure", Message::NotFound);
            }
        }
        Some(Tool::Export(requested)) => operation.run(
            "contacts.tools.export_failure",
            export_vcard(store, requested.map(|id| vec![id]), move || {
                operation.owner.is_live()
                    && requested.is_none_or(|id| selected.get_untracked() == Some(id))
            }),
            |()| {},
        ),
        Some(tool) => active.set(Some(tool)),
        None => {}
    })
    .child(dynamic(move || {
        entry(
            Icon::Plus,
            "contacts.tools.new_group",
            Tool::NewGroup(account()),
        )
    }))
    .child(dynamic(move || {
        current_group.get().map(|id| {
            view()
                .child(entry(
                    Icon::Compose,
                    "contacts.tools.write_group",
                    Tool::WriteGroup(id),
                ))
                .child(groups.with(|groups| {
                    groups
                        .iter()
                        .any(|group| group.id == id && group.source.is_none())
                        .then(|| {
                            entry(
                                Icon::Users,
                                "contacts.team.review_menu",
                                Tool::ReviewGroup(id),
                            )
                        })
                }))
                .child(entry(
                    Icon::FileText,
                    "contacts.tools.rename_group",
                    Tool::RenameGroup(id),
                ))
                .child(
                    ui::danger_menu_item(
                        Some(Icon::Trash),
                        tr("contacts.tools.delete_group"),
                        move || {
                            pending.replace(Some(Tool::DeleteGroup(id)));
                        },
                    )
                    .disabled(move || operation.busy.get()),
                )
        })
    }))
    .child(dynamic(move || {
        add_member().map(|id| entry(Icon::Plus, "contacts.tools.add_member", Tool::AddMember(id)))
    }))
    .child(dynamic(move || {
        remove_member().map(|(group, contact)| {
            entry(
                Icon::Minus,
                "contacts.tools.remove_member",
                Tool::RemoveMember(group, contact),
            )
        })
    }))
    .child(ui::menu_separator())
    .child(entry(
        Icon::File,
        "contacts.tools.import_menu",
        Tool::Import,
    ))
    .child(entry(
        Icon::Table,
        "contacts.team.roster_menu",
        Tool::Roster,
    ))
    .child(dynamic(move || {
        selected.get().map(|id| {
            let label = if vcard::native_save_dialog() {
                "contacts.tools.export_selected"
            } else {
                "contacts.tools.copy_selected"
            };
            entry(Icon::Download, label, Tool::Export(Some(id)))
        })
    }))
    .child(entry(
        Icon::Download,
        if vcard::native_save_dialog() {
            "contacts.tools.export_all"
        } else {
            "contacts.tools.copy_all"
        },
        Tool::Export(None),
    ))
    .child(entry(
        Icon::Undo,
        "contacts.tools.forgotten_menu",
        Tool::Forgotten,
    ))
    .child(when(
        move || store.has_accounts(),
        move || {
            view().child(ui::menu_separator()).child(dynamic(move || {
                entry(
                    Icon::Refresh,
                    "contacts.tools.sync_menu",
                    Tool::Sync(account().or_else(group_account)),
                )
            }))
        },
    ));

    view()
        .child(menu)
        .child(dynamic(move || match active.get() {
            Some(Tool::NewGroup(account)) => {
                groups::edit_name(store, operation, None, account, close).into_element()
            }
            Some(Tool::RenameGroup(id)) => {
                let group = groups.with_untracked(|groups| {
                    groups
                        .iter()
                        .find(|group| group.id == id)
                        .map(|group| (id, group.name.clone()))
                });
                match group {
                    Some(group) => {
                        groups::edit_name(store, operation, Some(group), None, close).into_element()
                    }
                    None => dialog(
                        tr("contacts.tools.rename_title"),
                        view()
                            .child(ui::dialog_body().child(ui::note(|| Message::NotFound.text())))
                            .child(ui::dialog_footer(
                                view().flex_1().flex_row().justify_end().child(
                                    ui::button(Variant::Outline, tr("common.close"))
                                        .on_press(close),
                                ),
                            )),
                        close,
                        false,
                    )
                    .into_element(),
                }
            }
            Some(Tool::AddMember(id)) => {
                groups::add_member(store, operation, groups, id, close).into_element()
            }
            Some(Tool::WriteGroup(id)) => groups::preview(
                store,
                nav,
                groups::Audience::Group(id),
                Purpose::Write,
                close,
            )
            .into_element(),
            Some(Tool::ReviewGroup(id)) => review::dialog(store, id, close).into_element(),
            Some(Tool::Import) => vcard::import(store, operation, close).into_element(),
            Some(Tool::Roster) => roster::dialog(store, close).into_element(),
            Some(Tool::Sync(account)) => sync(store, operation, account, close).into_element(),
            Some(Tool::Forgotten) => forgotten(store, operation, close).into_element(),
            _ => view().into_element(),
        }))
}

/// Keeps one operation in flight. Mutations belong to the window once sent.
#[derive(Clone, Copy)]
struct Operation {
    store: Store,
    owner: Owner,
    busy: Signal<bool>,
}

impl Operation {
    fn new(store: Store) -> Self {
        Self {
            store,
            owner: Owner::current(),
            busy: signal(false),
        }
    }

    fn run<T: 'static>(
        self,
        failure_title: &'static str,
        task: impl Future<Output = Result<T, Message>> + 'static,
        done: impl FnOnce(T) + 'static,
    ) {
        if self.busy.get_untracked() {
            return;
        }
        self.busy.set(true);
        self.store.run_operation(async move {
            let result = task.await;
            self.busy.try_set(false);
            match result {
                Ok(value) if self.owner.is_live() => done(value),
                Ok(_) => {}
                Err(error) => self.store.report(failure_title, error),
            }
        });
    }
}

fn dialog(
    title: impl Fn() -> String + Clone + 'static,
    content: impl IntoElement,
    on_close: impl Fn() + Copy + 'static,
    fill_compact: bool,
) -> impl IntoElement {
    let placement = if fill_compact && ui::is_compact() {
        ModalPlacement::Fill
    } else {
        ModalPlacement::Center
    };
    ui::modal(
        title.clone(),
        ui::DIALOG_WIDTH,
        placement,
        on_close,
        view()
            .when(placement == ModalPlacement::Fill, |view| view.flex_1())
            .min_h(px(0.0))
            .child(ui::dialog_title(title, on_close))
            .child(content),
    )
}

fn cancel(busy: impl Fn() -> bool + 'static, close: impl Fn() + 'static) -> impl IntoElement {
    ui::button(Variant::Outline, tr("common.cancel"))
        .disabled(busy)
        .on_press(close)
}

/// The addresses removed from the collected contacts, each of which may be
/// let back in.
fn forgotten(
    store: Store,
    operation: Operation,
    close: impl Fn() + Copy + 'static,
) -> impl IntoElement {
    let addresses = resource(
        move || Some(store.contacts_revision()),
        move |_, _| async move { store.forgotten_addresses().await },
    );
    let rows = dynamic(move || {
        if let Some(error) = addresses.error() {
            return ui::error_state(
                "contacts.tools.forgotten_failure",
                error.text(),
                "common.retry",
                move || addresses.refetch(),
            )
            .into_element();
        }
        let Some(list) = addresses.with(|list| list.cloned()) else {
            return ui::loading_banner("contacts.loading").into_element();
        };
        if list.is_empty() {
            return ui::note(tr("contacts.tools.forgotten_empty")).into_element();
        }
        let rows: Vec<_> = list
            .into_iter()
            .map(|address| {
                let label = address.clone();
                view()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .py_1()
                    .child(text(label).truncate().flex_1())
                    .child(
                        ui::sized_button(
                            Variant::Ghost,
                            ButtonSize::Sm,
                            tr("contacts.tools.forgotten_restore"),
                        )
                        .disabled(move || operation.busy.get())
                        .on_press(move || {
                            operation.run(
                                "contacts.tools.forgotten_failure",
                                store.restore_forgotten_address(address.clone()),
                                |()| {},
                            );
                        }),
                    )
            })
            .collect();
        scroll()
            .flex_grow(1.0)
            .min_h(px(0.0))
            .child(view().children(rows))
            .into_element()
    });
    let on_close = move || {
        if !operation.busy.get_untracked() {
            close();
        }
    };
    dialog(
        tr("contacts.tools.forgotten_title"),
        view()
            .min_h(px(0.0))
            .when(!ui::is_compact(), |body| {
                body.max_h(move || px((window().height.0 - 48.0).min(560.0)))
            })
            .child(
                ui::dialog_body()
                    .min_h(px(0.0))
                    .flex_grow(1.0)
                    .gap_3()
                    .child(ui::note(tr("contacts.tools.forgotten_hint")))
                    .child(rows),
            )
            .child(ui::dialog_footer(
                view().flex_1().flex_row().justify_end().child(
                    ui::button(Variant::Outline, tr("common.close"))
                        .disabled(move || operation.busy.get())
                        .on_press(on_close),
                ),
            )),
        on_close,
        true,
    )
}

fn sync(
    store: Store,
    operation: Operation,
    preferred: Option<AccountId>,
    close: impl Fn() + Copy + 'static,
) -> impl IntoElement {
    let accounts = resource(
        || Some(()),
        move |(), _| async move { store.contact_sync_accounts().await },
    );
    let chosen = signal(preferred);
    let active_account = computed(move || {
        accounts.with(|accounts| {
            accounts.and_then(|accounts| {
                let chosen = chosen.get();
                if accounts.len() == 1 {
                    accounts.first().map(|(id, _)| *id)
                } else {
                    chosen.filter(|selected| accounts.iter().any(|(id, _)| id == selected))
                }
            })
        })
    });
    let on_close = move || {
        if !operation.busy.get_untracked() {
            close();
        }
    };
    let unavailable =
        move || accounts.loading() || accounts.error().is_some() || active_account.get().is_none();
    dialog(
        tr("contacts.tools.sync_title"),
        view()
            .child(ui::dialog_body().gap_3().child(dynamic(move || {
                if let Some(error) = accounts.error() {
                    return ui::error_state(
                        "contacts.tools.sync_failure",
                        error.text(),
                        "common.retry",
                        move || accounts.refetch(),
                    )
                    .into_element();
                }
                if accounts.loading() {
                    return ui::loading_banner("contacts.loading").into_element();
                }
                if !accounts.with(|value| value.is_some_and(|value| !value.is_empty())) {
                    return ui::note(tr("contacts.tools.no_sync_accounts")).into_element();
                }
                ui::menu(
                    ui::menu_button(
                        ui::ButtonSize::Md,
                        move || {
                            accounts.with(|accounts| {
                                accounts
                                    .and_then(|accounts| {
                                        accounts
                                            .iter()
                                            .find(|(id, _)| Some(*id) == active_account.get())
                                    })
                                    .map_or_else(
                                        tr("contacts.tools.sync_choose"),
                                        |(_, address)| address.to_string(),
                                    )
                            })
                        },
                        tr("contacts.tools.sync_choose"),
                    ),
                    false,
                )
                .child(dynamic(move || {
                    accounts.with(|accounts| {
                        accounts
                            .into_iter()
                            .flatten()
                            .map(|(id, address)| {
                                let id = *id;
                                let address = address.clone();
                                ui::check_menu_item(
                                    move || address.to_string(),
                                    move || Some(id) == active_account.get(),
                                    move || chosen.set(Some(id)),
                                )
                                .disabled(move || operation.busy.get())
                            })
                            .collect::<Vec<_>>()
                    })
                }))
                .into_element()
            })))
            .child(ui::dialog_footer(
                view()
                    .flex_1()
                    .flex_row()
                    .justify_end()
                    .gap_2()
                    .child(cancel(move || operation.busy.get(), on_close))
                    .child(
                        ui::button(Variant::Primary, tr("contacts.tools.sync_submit"))
                            .disabled(move || unavailable() || operation.busy.get())
                            .busy(move || operation.busy.get())
                            .on_press(move || {
                                if let Some(account) = active_account.get_untracked() {
                                    operation.run(
                                        "contacts.tools.sync_failure",
                                        store.sync_address_book(account),
                                        move |()| close(),
                                    );
                                }
                            }),
                    ),
            )),
        on_close,
        false,
    )
}
