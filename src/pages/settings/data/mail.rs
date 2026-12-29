//! Export and import of a folder's or a whole account's mail.

#[cfg(test)]
mod tests;

use std::path::PathBuf;

use fluxmail_proto::{
    AccountId, ArchiveFormat, ArchiveSource, MailboxId, MailboxRole, SearchScope,
};
use nsh_core::prelude::*;

use super::{Picker, folder_label, status};
use crate::{
    i18n::tr,
    mail_security::sanitize_filename,
    nav::folder_sort_rank,
    picked_file::PickedFile,
    store::{ExportFilter, ExportSource, ImportSource, Message, Store},
    ui::{self, Variant, reader::can_save_files},
};

/// What an export reads and an import fills.
#[derive(Clone, PartialEq)]
enum Target {
    Folder {
        id: MailboxId,
        account: AccountId,
        name: SharedString,
    },
    Account {
        id: AccountId,
        name: SharedString,
    },
}

impl Target {
    /// The system picker can remain open while the account or mailbox goes
    /// away. Leaving the view alone is fine if the original target survives.
    fn check(&self, store: Store, current: Memo<Option<Self>>) -> Result<(), Message> {
        let valid = untracked(|| {
            if current
                .try_get()
                .is_some_and(|selected| selected.as_ref() != Some(self))
            {
                return false;
            }
            match self {
                Self::Account { id, name } => store
                    .accounts()
                    .iter()
                    .any(|account| account.id == *id && account.address.as_str() == name.as_ref()),
                Self::Folder { id, account, .. } => {
                    store.account_ids().contains(account)
                        && store
                            .managed_folder(*id)
                            .is_some_and(|folder| folder.account == *account && folder.selectable)
                }
            }
        });
        valid
            .then_some(())
            .ok_or(Message::Label("data.mail.selection.changed"))
    }
}

type AccountChoice = (AccountId, SharedString);
type FolderChoice = (MailboxId, SharedString);

/// Pick a default only once, including when the first accounts arrive after
/// mounting. A later refresh must never pick a different account for us.
fn active_account(
    accounts: Memo<Vec<AccountChoice>>,
    picked: Signal<Option<AccountId>>,
) -> Memo<Option<AccountChoice>> {
    effect(move || {
        if picked.get_untracked().is_none()
            && let Some(id) = accounts.with(|accounts| accounts.first().map(|(id, _)| *id))
        {
            picked.set(Some(id));
        }
    });
    computed(move || {
        let id = picked.get()?;
        accounts.with(|accounts| accounts.iter().find(|(known, _)| *known == id).cloned())
    })
}

fn active_target(
    account: Memo<Option<AccountChoice>>,
    folders: Memo<Vec<FolderChoice>>,
    picked: Signal<Option<MailboxId>>,
) -> Memo<Option<Target>> {
    computed(move || {
        let (account, name) = account.get()?;
        match picked.get() {
            None => Some(Target::Account { id: account, name }),
            Some(id) => folders.with(|folders| {
                let (_, name) = folders.iter().find(|(known, _)| *known == id)?;
                Some(Target::Folder {
                    id,
                    account,
                    name: name.clone(),
                })
            }),
        }
    })
}

pub(super) fn section(store: Store) -> impl IntoElement {
    let picked_account = signal(None::<AccountId>);
    let picked_folder = signal(None::<MailboxId>);
    let accounts = computed(move || {
        store
            .accounts()
            .into_iter()
            .map(|account| (account.id, SharedString::from(account.address.to_string())))
            .collect::<Vec<_>>()
    });
    let account = active_account(accounts, picked_account);
    let folders = computed(move || {
        let Some((id, _)) = account.get() else {
            return Vec::new();
        };
        let mut folders = store.account_folders(id);
        folders.retain(|folder| folder.selectable);
        folders.sort_unstable_by(|a, b| {
            folder_sort_rank(a)
                .cmp(&folder_sort_rank(b))
                .then_with(|| a.path.cmp(&b.path))
        });
        folders
            .iter()
            .map(|folder| (folder.id, SharedString::from(folder_label(folder))))
            .collect::<Vec<_>>()
    });
    let target = active_target(account, folders, picked_folder);
    ui::section(
        tr("data.mail.title"),
        when(
            move || accounts.with(Vec::is_empty),
            || ui::note(tr("data.mail.no_accounts")),
        )
        .otherwise(move || {
            view()
                .gap_5()
                .child(
                    view()
                        .gap_1()
                        .child(ui::caption(tr("data.mail.account")))
                        .child(dynamic(move || {
                            let trigger = ui::dropdown_field_trigger(
                                move || {
                                    account.get().map(|(_, name)| name).unwrap_or_else(|| {
                                        nsh_core::t!("data.mail.selection.account").into()
                                    })
                                },
                                tr("data.mail.account"),
                                || true,
                            );
                            ui::menu(trigger, false).children(
                                accounts
                                    .get()
                                    .into_iter()
                                    .map(|(id, name)| {
                                        ui::check_menu_item(
                                            move || name.to_string(),
                                            move || {
                                                account.with(|now| {
                                                    now.as_ref().is_some_and(|(now, _)| *now == id)
                                                })
                                            },
                                            move || {
                                                if picked_account.get_untracked() == Some(id) {
                                                    return;
                                                }
                                                batch(|| {
                                                    picked_account.set(Some(id));
                                                    picked_folder.set(None);
                                                });
                                            },
                                        )
                                    })
                                    .collect::<Vec<_>>(),
                            )
                        })),
                )
                .child(
                    view()
                        .gap_1()
                        .child(ui::caption(tr("data.mail.folder")))
                        .child(dynamic(move || {
                            let whole =
                                move || target.with(|t| matches!(t, Some(Target::Account { .. })));
                            let trigger = ui::dropdown_field_trigger(
                                move || {
                                    target.with(|target| match target {
                                        Some(Target::Folder { name, .. }) => name.clone(),
                                        Some(Target::Account { .. }) => {
                                            nsh_core::t!("data.mail.all_folders").into()
                                        }
                                        None => nsh_core::t!("data.mail.selection.folder").into(),
                                    })
                                },
                                tr("data.mail.folder"),
                                move || account.with(Option::is_some),
                            );
                            ui::menu(trigger, false)
                                .child(ui::check_menu_item(
                                    tr("data.mail.all_folders"),
                                    whole,
                                    move || picked_folder.set(None),
                                ))
                                .children(
                                    folders
                                        .get()
                                        .into_iter()
                                        .map(|(id, name)| {
                                            ui::check_menu_item(
                                                move || name.to_string(),
                                                move || picked_folder.get() == Some(id),
                                                move || picked_folder.set(Some(id)),
                                            )
                                        })
                                        .collect::<Vec<_>>(),
                                )
                        })),
                )
                .child(forms(store, target))
        }),
    )
}

/// The export and import of one folder, for the mail's folder dialog.
pub(in crate::pages) fn folder_transfer(store: Store, mailbox: MailboxId) -> impl IntoElement {
    let target = computed(move || {
        store
            .managed_folder(mailbox)
            .filter(|folder| folder.selectable && store.account_ids().contains(&folder.account))
            .map(|folder| Target::Folder {
                id: mailbox,
                account: folder.account,
                name: folder_label(&folder).into(),
            })
    });
    view()
        .gap_5()
        .child(status::view(store, status::Place::Dialog))
        .child(forms(store, target))
}

fn forms(store: Store, target: Memo<Option<Target>>) -> impl IntoElement {
    let picker = Picker::new(store);
    view()
        .gap_5()
        .child(when(
            move || target.with(Option::is_none),
            || ui::inline_error(tr("data.mail.selection.changed")),
        ))
        .child(if can_save_files() {
            export_form(store, picker, target).into_element()
        } else {
            ui::note(tr("data.export.phone")).into_element()
        })
        .child(import_form(store, picker, target))
        .child(picker.feedback())
}

fn export_form(store: Store, picker: Picker, target: Memo<Option<Target>>) -> impl IntoElement {
    let format = signal(ArchiveFormat::Mbox);
    let filter = signal(ExportFilter::All);
    let local_only = signal(false);
    let whole = move || target.with(|target| matches!(target, Some(Target::Account { .. })));
    let export = move || {
        let Some(chosen) = target.get_untracked() else {
            return;
        };
        let (format, filter) = (format.get_untracked(), filter.get_untracked());
        let originals = if local_only.get_untracked() {
            ArchiveSource::LocalOnly
        } else {
            ArchiveSource::FetchMissing
        };
        picker.run(async move {
            let (source, name) = match chosen.clone() {
                Target::Folder { id, name, .. } if format == ArchiveFormat::Mbox => {
                    let file = sanitize_filename(Some(name.as_ref()), "mail").name;
                    let picked = file_dialog()
                        .title(nsh_core::t!("data.export.title"))
                        .button_label(nsh_core::t!("data.export.submit"))
                        .file_name(format!("{file}.mbox"))
                        .save_file()
                        .await
                        .map_err(Message::Unavailable)?;
                    if let Some(path) = picked {
                        chosen.check(store, target)?;
                        let source = ExportSource::FolderFile {
                            mailbox: id,
                            filter,
                        };
                        store.export_mail(source, originals, name, path);
                    }
                    return Ok(());
                }
                Target::Folder { id, name, .. } => (ExportSource::FolderMaildir(id), name),
                Target::Account { id, name } => (
                    ExportSource::Account {
                        account: id,
                        format,
                    },
                    name,
                ),
            };
            if let Some(parent) = pick_folder("data.export.title", "data.export.submit").await? {
                chosen.check(store, target)?;
                store.export_mail(source, originals, name, parent);
            }
            Ok(())
        });
    };
    view()
        .gap_3()
        .child(ui::group_heading(tr("data.export.title")))
        .child(
            view()
                .gap_1()
                .child(ui::caption(tr("data.export.format")))
                .child(
                    ui::choice(
                        "data.export.format",
                        vec![
                            ui::option(ArchiveFormat::Mbox, "data.export.mbox"),
                            ui::option(ArchiveFormat::Maildir, "data.export.maildir"),
                        ],
                        move || format.get(),
                        move |next| format.set(next),
                    )
                    .stacked(),
                )
                .child(ui::note(move || {
                    nsh_core::t!(match format.get() {
                        ArchiveFormat::Maildir => "data.export.maildir_hint",
                        ArchiveFormat::Mbox if whole() => "data.export.mbox_account_hint",
                        ArchiveFormat::Mbox => "data.export.mbox_hint",
                    })
                })),
        )
        .child(when(
            move || format.get() == ArchiveFormat::Mbox && !whole(),
            move || {
                view()
                    .gap_1()
                    .child(ui::caption(tr("data.export.messages")))
                    .child(
                        ui::choice(
                            "data.export.messages",
                            vec![
                                ui::option(ExportFilter::All, "data.export.all"),
                                ui::option(ExportFilter::Unread, "data.export.unread"),
                                ui::option(ExportFilter::Starred, "data.export.starred"),
                            ],
                            move || filter.get(),
                            move |next| filter.set(next),
                        )
                        .stacked(),
                    )
            },
        ))
        .child(export_coverage(store, target, move || {
            !whole() && format.get() == ArchiveFormat::Mbox && filter.get() != ExportFilter::All
        }))
        .child(ui::switch_row(
            "data.export.archive.local_only",
            Some("data.export.archive.local_hint"),
            move || local_only.get(),
            move |next| local_only.set(next),
        ))
        .child(
            ui::button(Variant::Outline, tr("data.export.open"))
                .self_start()
                .disabled(move || picker.blocked() || target.with(Option::is_none))
                .on_press(export),
        )
}

/// Count original files independently of indexed text and cached attachments.
/// A transfer can update thousands of messages, so recount once it finishes.
fn export_coverage(
    store: Store,
    target: Memo<Option<Target>>,
    filtered: impl Fn() -> bool + Copy + 'static,
) -> impl IntoElement {
    let scope = move || {
        if store.transferring() {
            return None;
        }
        target.with(|target| match target {
            Some(Target::Folder { id, .. }) => Some(SearchScope::Mailbox(*id)),
            Some(Target::Account { id, .. }) => Some(SearchScope::Account(*id)),
            None => None,
        })
    };
    let coverage = resource(
        move || Some((scope()?, store.mail_revision())),
        move |(scope, _), _| async move { store.local_mail_coverage(scope).await },
    );
    dynamic(move || {
        if scope().is_none() {
            return view().hidden().into_element();
        }
        if coverage.loading() {
            return ui::note(tr("mail.advanced.counting")).into_element();
        }
        let Some(held) = coverage.get().filter(|_| coverage.error().is_none()) else {
            return ui::retry_state("data.export.coverage.failed", move || coverage.refetch())
                .into_element();
        };
        view()
            .gap_1()
            .child(ui::note(move || {
                nsh_core::t!(
                    if filtered() {
                        "data.export.coverage.before_filter"
                    } else {
                        "data.export.coverage.total"
                    },
                    messages = held.messages,
                    originals = held.originals,
                    missing = held.messages.saturating_sub(held.originals)
                )
            }))
            .child((held.incomplete_folders > 0).then(|| {
                ui::note(move || {
                    nsh_core::t!(
                        "data.export.coverage.older",
                        count = held.incomplete_folders
                    )
                })
            }))
            .into_element()
    })
}

fn import_form(store: Store, picker: Picker, target: Memo<Option<Target>>) -> impl IntoElement {
    let folder = move || target.with(|target| matches!(target, Some(Target::Folder { .. })));
    let maildrop = computed(move || {
        target.with(|target| matches!(target, Some(Target::Folder { id, account, .. })
            if store.pop3_import_account(*account).is_some()
                && store.managed_folder(*id).is_some_and(|folder| folder.role == MailboxRole::Inbox)))
    });
    let import_files = move || {
        let Some(chosen @ Target::Folder { .. }) = target.get_untracked() else {
            return;
        };
        picker.run(async move {
            // Mail apps name mbox files as they like: any file may be chosen
            // and its content decides.
            let paths = file_dialog()
                .title(nsh_core::t!("data.import.title"))
                .button_label(nsh_core::t!("data.import.submit"))
                .open_files()
                .await
                .map_err(Message::Unavailable)?;
            if !paths.is_empty() {
                let files = PickedFile::all(paths);
                chosen.check(store, target)?;
                if let Target::Folder { id, name, .. } = chosen {
                    store.import_mail(ImportSource::Files { files, mailbox: id }, name);
                }
            }
            Ok(())
        });
    };
    let import_maildir = move || {
        let Some(chosen) = target.get_untracked() else {
            return;
        };
        picker.run(async move {
            if let Some(path) = pick_folder("data.import.title", "data.import.submit").await? {
                chosen.check(store, target)?;
                match chosen {
                    Target::Folder { id, name, .. } => {
                        store.import_mail(ImportSource::Maildir { path, mailbox: id }, name);
                    }
                    Target::Account { id, name } => {
                        store.import_mail(
                            ImportSource::MaildirTree {
                                path,
                                account: id,
                                local_inbox: None,
                            },
                            name,
                        );
                    }
                }
            }
            Ok(())
        });
    };
    view()
        .gap_3()
        .child(ui::group_heading(tr("data.import.title")))
        .child(when(
            move || target.with(Option::is_some),
            move || {
                ui::note(move || {
                    if maildrop.get() {
                        return nsh_core::t!("data.import.pop3.inbox_hint");
                    }
                    if can_save_files() && target.with(|selected| {
                        matches!(selected, Some(Target::Account { id, .. }) if store.pop3_import_account(*id).is_some())
                    }) {
                        return nsh_core::t!("data.import.pop3.hint");
                    }
                    nsh_core::t!(match (folder(), can_save_files()) {
                        (true, true) => "data.import.folder_hint",
                        (true, false) => "data.import.phone_hint",
                        (false, true) => "data.import.account_hint",
                        (false, false) => "data.import.phone_account_hint",
                    })
                })
            },
        ))
        .child(
            view()
                .flex_row()
                .flex_wrap()
                .gap_2()
                .child(when(folder, move || {
                    ui::button(Variant::Outline, tr("data.import.files"))
                        .disabled(move || picker.blocked() || maildrop.get())
                        .on_press(import_files)
                }))
                // A phone hands over a copy of the whole folder, which can
                // fill its storage.
                .child(can_save_files().then(|| {
                    ui::button(Variant::Outline, tr("data.import.maildir"))
                        .disabled(move || picker.blocked() || maildrop.get() || target.with(Option::is_none))
                        .on_press(import_maildir)
                })),
        )
}

async fn pick_folder(
    title: &'static str,
    button: &'static str,
) -> Result<Option<PathBuf>, Message> {
    file_dialog()
        .title(nsh_core::t!(title))
        .button_label(nsh_core::t!(button))
        .open_folder()
        .await
        .map_err(Message::Unavailable)
}
