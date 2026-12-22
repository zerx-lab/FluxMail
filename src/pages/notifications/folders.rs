//! The folders whose new mail alerts differently than the default, where an
//! inbox alerts and any other folder does not.

use fluxmail_proto::{Mailbox, MailboxId, MailboxNotify, MailboxRole};
use nsh_core::prelude::*;

use super::EngineSettings;
use crate::{
    i18n::tr,
    nav::folder_sort_rank,
    pages::settings::folder_label,
    store::Store,
    ui::{self, ButtonSize, Icon, Variant},
};

pub(super) fn section(store: Store, engine: EngineSettings) -> impl IntoElement {
    ui::section(
        tr("notifications.folders.title"),
        view()
            .gap_4()
            .child(ui::note(tr("notifications.folders.hint")))
            .child(engine.show(move || exceptions(store, engine))),
    )
}

fn exceptions(store: Store, engine: EngineSettings) -> impl IntoElement {
    // A folder deleted since leaves its choice behind; there is nothing to
    // show of it.
    let chosen = computed(move || {
        let mut chosen = engine.alerts.settings().unwrap_or_default().folders;
        chosen.retain(|folder| store.managed_folder(folder.mailbox).is_some());
        chosen
    });
    let busy = signal(false);
    let set = move |mailbox: MailboxId, notify: Option<bool>| {
        if busy.get_untracked() {
            return;
        }
        busy.set(true);
        store.run_operation(async move {
            let result = store.set_mailbox_notify(mailbox, notify).await;
            busy.try_set(false);
            if let Err(message) = result {
                store.report("notifications.settings_failed", message);
            }
        });
    };
    view()
        .gap_4()
        .child(when(
            move || chosen.with(|chosen| !chosen.is_empty()),
            move || {
                ui::list(each(
                    move || chosen.get(),
                    |folder: &MailboxNotify| folder.mailbox.get(),
                    move |folder, index| row(store, folder, index, busy, set),
                ))
            },
        ))
        .child(add_menu(store, chosen, set))
}

fn row(
    store: Store,
    folder: ReadSignal<MailboxNotify>,
    index: ReadSignal<usize>,
    busy: Signal<bool>,
    set: impl Fn(MailboxId, Option<bool>) + Copy + 'static,
) -> impl IntoElement {
    let mailbox = folder.with_untracked(|folder| folder.mailbox);
    let name = move || {
        store
            .managed_folder(mailbox)
            .map(|folder| folder_label(&folder))
            .unwrap_or_default()
    };
    ui::list_row(
        index,
        ui::icon(Icon::Folder, ui::IconSize::Sm),
        move || SharedString::from(name()),
        move || {
            Some(SharedString::from(nsh_core::t!(if folder.get().notify {
                "notifications.folders.alerts"
            } else {
                "notifications.folders.silent"
            })))
        },
        ui::list_status(
            move || {
                store
                    .folder_account(mailbox)
                    .map(|account| store.folder_account_address(account))
                    .unwrap_or_default()
            },
            || false,
        ),
        view().flex_row().child(
            ui::button(Variant::Ghost, tr("notifications.folders.reset"))
                .accessibility_label(move || {
                    Some(SharedString::from(nsh_core::t!(
                        "notifications.folders.reset_name",
                        folder = name()
                    )))
                })
                .disabled(busy)
                .on_press(move || set(mailbox, None)),
        ),
    )
}

/// Offers every folder without a choice yet; picking one turns its default
/// around.
fn add_menu(
    store: Store,
    chosen: Memo<Vec<MailboxNotify>>,
    set: impl Fn(MailboxId, Option<bool>) + Copy + 'static,
) -> impl IntoElement {
    let offered = computed(move || {
        let accounts = store.accounts();
        let several = accounts.len() > 1;
        let mut offered = Vec::new();
        for account in accounts {
            let mut folders = store.account_folders(account.id);
            folders.retain(|folder| {
                folder.selectable
                    && chosen.with(|chosen| chosen.iter().all(|known| known.mailbox != folder.id))
            });
            folders.sort_unstable_by(|a, b| {
                folder_sort_rank(a)
                    .cmp(&folder_sort_rank(b))
                    .then_with(|| a.path.cmp(&b.path))
            });
            offered.extend(folders.iter().map(|folder| {
                let owner = several.then(|| account.address.to_string());
                (folder.id, !alerts_by_default(folder), choice(folder, owner))
            }));
        }
        offered
    });
    when(
        move || offered.with(|offered| !offered.is_empty()),
        move || {
            view().flex_row().child(dynamic(move || {
                ui::menu(
                    ui::menu_button(
                        ButtonSize::Md,
                        || nsh_core::t!("notifications.folders.add"),
                        || nsh_core::t!("notifications.folders.add"),
                    ),
                    false,
                )
                .children(
                    offered
                        .get()
                        .into_iter()
                        .map(|(id, notify, label)| {
                            ui::menu_item(
                                None,
                                move || label.clone(),
                                move || set(id, Some(notify)),
                            )
                        })
                        .collect::<Vec<_>>(),
                )
            }))
        },
    )
}

fn alerts_by_default(folder: &Mailbox) -> bool {
    folder.role == MailboxRole::Inbox
}

/// What picking `folder` does, with its account where there are several.
fn choice(folder: &Mailbox, account: Option<String>) -> String {
    let mut name = folder_label(folder);
    if let Some(account) = account {
        name = nsh_core::t!(
            "notifications.folders.of_account",
            folder = name,
            account = account
        );
    }
    if alerts_by_default(folder) {
        nsh_core::t!("notifications.folders.mute", folder = name)
    } else {
        nsh_core::t!("notifications.folders.alert", folder = name)
    }
}
