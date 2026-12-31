//! Export and import of a folder's or a whole account's mail.

mod preview;
#[cfg(test)]
mod tests;

use std::path::PathBuf;

use fluxmail_proto::{
    AccountId, ArchiveFilter, ArchiveFormat, ArchiveSource, ExportFilter, ExportSource, MailboxId,
    MailboxRole, SearchScope,
};
use jiff::{Timestamp, civil::Date};
use nsh_core::prelude::*;

use super::{Picker, folder_label, period::Period, status};
use crate::{
    i18n::tr,
    mail_security::sanitize_filename,
    nav::folder_sort_rank,
    picked_file::PickedFile,
    store::{ExportSource as ArchiveExport, ImportSource, MailExport, Message, Store},
    ui::{self, Variant, reader::can_save_files},
};

/// What an export reads and an import fills.
#[derive(Clone, PartialEq)]
pub(super) enum Target {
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

/// What an export reads, and its name.
type Source = (ExportSource, SharedString);

impl Target {
    pub(super) fn source(self) -> Source {
        match self {
            Self::Folder { id, name, .. } => (ExportSource::Mailbox(id), name),
            Self::Account { id, name } => (ExportSource::Account(id), name),
        }
    }
}

/// Which messages by their marks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Marked {
    All,
    Unread,
    Starred,
}

pub(super) fn section(store: Store) -> impl IntoElement {
    let (target, account, folder) = pickers(store, None);
    when(
        move || !store.has_accounts(),
        || {
            ui::form_section(
                tr("data.mail.title"),
                ui::form().row(ui::note(tr("data.mail.no_accounts"))),
            )
        },
    )
    .otherwise(move || {
        view()
            .gap_6()
            .child(ui::form_section(
                tr("data.mail.title"),
                ui::form().row(account()).row(folder()),
            ))
            .child(forms(store, target))
    })
}

/// The rows choosing an account, at first `preferred`, and one or all of its
/// folders, after what they choose.
pub(super) fn pickers(
    store: Store,
    preferred: Option<AccountId>,
) -> (
    Memo<Option<Target>>,
    impl Fn() -> ui::Setting + Copy,
    impl Fn() -> ui::Setting + Copy,
) {
    let picked_account = signal(preferred);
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
    let account_row = move || {
        ui::setting(tr("data.mail.account")).field(dynamic(move || {
            let trigger = ui::dropdown_field_trigger(
                move || {
                    account
                        .get()
                        .map(|(_, name)| name)
                        .unwrap_or_else(|| nsh_core::t!("data.mail.selection.account").into())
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
                                account.with(|now| now.as_ref().is_some_and(|(now, _)| *now == id))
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
        }))
    };
    let folder_row = move || {
        ui::setting(tr("data.mail.folder")).field(dynamic(move || {
            let whole = move || target.with(|t| matches!(t, Some(Target::Account { .. })));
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
        }))
    };
    (target, account_row, folder_row)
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
    let export = if can_save_files() {
        let source = computed(move || target.get().map(Target::source));
        let (form, button) = export_form(store, picker, source, ui::form());
        form.row(
            view()
                .flex_row()
                .justify_end()
                .child(button(Variant::Primary)),
        )
    } else {
        ui::form().row(ui::note(tr("data.export.phone")))
    };
    view()
        .gap_6()
        .child(when(
            move || target.with(Option::is_none),
            || ui::inline_error(tr("data.mail.selection.changed")),
        ))
        .child(ui::form_section(tr("data.export.title"), export))
        .child(import_form(store, picker, target))
        .child(picker.feedback())
}

/// The archive query never walks other server messages. Use it when the
/// scope can be represented exactly, never by dropping an active filter.
fn archive_export(export: &MailExport) -> Option<ArchiveExport> {
    let filter = &export.filter;
    if export.server
        || filter.since.is_some()
        || filter.before.is_some()
        || filter.has_attachments.is_some()
        || filter.from.is_some()
    {
        return None;
    }
    let filter = match (filter.unread, filter.flagged) {
        (None, None) => ArchiveFilter::All,
        (Some(true), None) => ArchiveFilter::Unread,
        (None, Some(true)) => ArchiveFilter::Starred,
        _ => return None,
    };
    match (&export.source, export.format) {
        (ExportSource::Mailbox(id), ArchiveFormat::Mbox) => Some(ArchiveExport::FolderFile {
            mailbox: *id,
            filter,
        }),
        (ExportSource::Mailbox(id), ArchiveFormat::Maildir) if filter == ArchiveFilter::All => {
            Some(ArchiveExport::FolderMaildir(*id))
        }
        (ExportSource::Account(id), format) if filter == ArchiveFilter::All => {
            Some(ArchiveExport::Account {
                account: *id,
                format,
            })
        }
        _ => None,
    }
}

/// The account must still be the same after the system file picker closes.
/// A folder can disappear or an account can switch delegated mailboxes.
fn binding(store: Store, source: &ExportSource) -> Option<(AccountId, u64)> {
    let account = match source {
        ExportSource::Mailbox(id) => store.managed_folder(*id).filter(|f| f.selectable)?.account,
        ExportSource::Account(id) => *id,
        ExportSource::Messages(_) => return None,
    };
    store
        .account_ids()
        .contains(&account)
        .then(|| (account, store.sender_epoch(account)))
}

/// The day `at` is on here.
fn day(at: i64) -> Option<Date> {
    let at = Timestamp::from_second(at).ok()?;
    Some(at.to_zoned_datetime(ui::local_zone()).date())
}

/// Adds to `form` which messages of `source` an export takes, unless they
/// were picked one by one, and how it is written; with it, the button that
/// starts the export.
pub(super) fn export_form(
    store: Store,
    picker: Picker,
    source: Memo<Option<Source>>,
    form: ui::Form,
) -> (ui::Form, impl Fn(Variant) -> AnyElement) {
    let format = signal(ArchiveFormat::Mbox);
    let period = signal(Period::All);
    let (first, last) = (signal(None::<i64>), signal(None::<i64>));
    let marked = signal(Marked::All);
    let files = signal(None::<bool>);
    let from = signal(String::new());
    let server = signal(true);
    let local_only = signal(false);
    let whole = move || source.with(|source| matches!(source, Some((ExportSource::Account(_), _))));
    let picked =
        move || source.with(|source| matches!(source, Some((ExportSource::Messages(_), _))));
    let filter = move || {
        let days = (
            first.get_untracked().and_then(day),
            last.get_untracked().and_then(day),
        );
        let (since, before) = ui::now_seconds()
            .and_then(day)
            .and_then(|today| {
                period
                    .get_untracked()
                    .bounds(days, today, &ui::local_zone())
            })
            .ok_or(Message::Label("data.export.period.invalid"))?;
        if since
            .zip(before)
            .is_some_and(|(since, before)| since >= before)
        {
            return Err(Message::Label("data.export.period.order"));
        }
        let from = from.get_untracked().trim().to_owned();
        let marked = marked.get_untracked();
        Ok(ExportFilter {
            since,
            before,
            unread: (marked == Marked::Unread).then_some(true),
            flagged: (marked == Marked::Starred).then_some(true),
            has_attachments: files.get_untracked(),
            from: (!from.is_empty()).then_some(from),
        })
    };
    let advanced = move || {
        period.get() != Period::All || files.get().is_some() || from.with(|s| !s.trim().is_empty())
    };
    let narrowed = move || advanced() || marked.get() != Marked::All;
    let unsupported = move || {
        !picked()
            && local_only.get()
            && (advanced()
                || (marked.get() != Marked::All
                    && (whole() || format.get() != ArchiveFormat::Mbox)))
    };
    let export = move || {
        let Some((chosen, name)) = source.get_untracked() else {
            return;
        };
        let bound = untracked(|| binding(store, &chosen));
        let picked = matches!(chosen, ExportSource::Messages(_));
        let offline = !picked && local_only.get_untracked();
        let filter = if picked {
            Ok(ExportFilter::default())
        } else {
            filter()
        };
        let (format, server) = (format.get_untracked(), !picked && server.get_untracked());
        picker.run(async move {
            let export = MailExport {
                source: chosen,
                filter: filter?,
                format,
                server,
            };
            let archive = archive_export(&export);
            if offline && archive.is_none() {
                return Err(Message::Label("data.export.archive.filters"));
            }
            let to = if export.is_one_file() {
                let file = sanitize_filename(Some(name.as_ref()), "mail").name;
                file_dialog()
                    .title(nsh_core::t!("data.export.title"))
                    .button_label(nsh_core::t!("data.export.submit"))
                    .file_name(format!("{file}.mbox"))
                    .save_file()
                    .await
                    .map_err(Message::Unavailable)?
            } else {
                pick_folder("data.export.title", "data.export.submit").await?
            };
            if let Some(to) = to {
                let changed = untracked(|| {
                    source.try_get().is_some_and(|current| {
                        current
                            .as_ref()
                            .is_none_or(|(id, title)| *id != export.source || *title != name)
                    }) || (!picked && (bound.is_none() || binding(store, &export.source) != bound))
                });
                if changed {
                    return Err(Message::Label("data.mail.selection.changed"));
                }
                if let Some(archive) = archive {
                    let originals = if offline {
                        ArchiveSource::LocalOnly
                    } else {
                        ArchiveSource::FetchMissing
                    };
                    store.export_archive(archive, originals, name, to);
                } else {
                    store.export_mail(export, name, to);
                }
            }
            Ok(())
        });
    };
    let filtered = move || !picked();
    let dated = move || filtered() && period.get() == Period::Custom;
    let form = form
        .row_when(filtered, move || {
            ui::setting(tr("data.export.period")).field(ui::select(
                "data.export.period",
                Period::ALL
                    .into_iter()
                    .map(|period| ui::option(period, period.label()))
                    .collect(),
                move || period.get(),
                move |next| period.set(next),
            ))
        })
        .row_when(dated, move || {
            ui::date_time_field("data.export.period.first", first, "data.export.period.pick")
                .past()
                .clearable()
                .date_only(|| true)
                .inline()
        })
        .row_when(dated, move || {
            ui::date_time_field("data.export.period.last", last, "data.export.period.pick")
                .past()
                .clearable()
                .after(move || first.get())
                .date_only(|| true)
                .inline()
        })
        .row_when(filtered, move || {
            ui::choice(
                "data.export.messages",
                vec![
                    ui::option(Marked::All, "data.export.all"),
                    ui::option(Marked::Unread, "data.export.unread"),
                    ui::option(Marked::Starred, "data.export.starred"),
                ],
                move || marked.get(),
                move |next| marked.set(next),
            )
            .stacked()
            .row()
        })
        .row_when(filtered, move || {
            ui::choice(
                "data.export.files",
                vec![
                    ui::option(None, "data.export.files.any"),
                    ui::option(Some(true), "data.export.files.with"),
                    ui::option(Some(false), "data.export.files.without"),
                ],
                move || files.get(),
                move |next| files.set(next),
            )
            .stacked()
            .row()
        })
        .row_when(filtered, move || {
            ui::text_field("data.export.from", from)
                .placeholder("data.export.from_example")
                .inline()
        })
        .row_when(filtered, move || {
            ui::switch_row(
                "data.export.server",
                Some("data.export.server_hint"),
                move || server.get(),
                move |on| server.set(on),
            )
            .disabled(move || local_only.get())
        })
        .row_when(filtered, move || {
            ui::switch_row(
                "data.export.archive.local_only",
                Some("data.export.archive.local_hint"),
                move || local_only.get(),
                move |on| {
                    batch(|| {
                        if on {
                            server.set(false);
                        }
                        local_only.set(on);
                    })
                },
            )
        })
        .row(
            ui::choice(
                "data.export.format",
                vec![
                    ui::option(ArchiveFormat::Mbox, "data.export.mbox"),
                    ui::option(ArchiveFormat::Maildir, "data.export.maildir"),
                ],
                move || format.get(),
                move |next| format.set(next),
            )
            .stacked()
            .row()
            .hint(move || {
                nsh_core::t!(match format.get() {
                    ArchiveFormat::Maildir => "data.export.maildir_hint",
                    ArchiveFormat::Mbox if whole() => "data.export.mbox_account_hint",
                    ArchiveFormat::Mbox => "data.export.mbox_hint",
                })
            }),
        )
        .row_when(filtered, move || {
            export_coverage(store, source, narrowed, server)
        })
        .row_when(unsupported, || {
            ui::inline_error(tr("data.export.archive.filters"))
        });
    let button = move |variant| {
        ui::button(variant, tr("data.export.open"))
            .disabled(move || picker.blocked() || unsupported() || source.with(Option::is_none))
            .on_press(export)
            .into_element()
    };
    (form, button)
}

/// Count original files independently of indexed text and cached attachments.
/// A transfer can update thousands of messages, so recount once it finishes.
fn export_coverage(
    store: Store,
    source: Memo<Option<Source>>,
    filtered: impl Fn() -> bool + Copy + 'static,
    server: Signal<bool>,
) -> impl IntoElement {
    let scope = move || {
        if store.transferring() {
            return None;
        }
        source.with(|source| match source {
            Some((ExportSource::Mailbox(id), _)) => Some(SearchScope::Mailbox(*id)),
            Some((ExportSource::Account(id), _)) => Some(SearchScope::Account(*id)),
            _ => None,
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
            .child((!server.get() && held.incomplete_folders > 0).then(|| {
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
    let (preview, dialog) =
        preview::controls(store, picker, target, move || maildrop.get() || !folder());
    let form = ui::form()
        .row_when(move || maildrop.get(), || ui::note(tr("data.import.pop3.inbox_hint")))
        .row_when(move || can_save_files() && target.with(|selected| {
            matches!(selected, Some(Target::Account { id, .. }) if store.pop3_import_account(*id).is_some())
        }), || ui::note(tr("data.import.pop3.hint")))
        .row(
        ui::setting(tr("data.import.files_row"))
            .hint(move || {
                if folder() {
                    String::new()
                } else {
                    nsh_core::t!("data.import.pick_folder")
                }
            })
            .control(
                ui::button(Variant::Outline, tr("data.import.files"))
                    .disabled(move || picker.blocked() || maildrop.get() || !folder())
                    .on_press(import_files),
            ),
    );
    let form = form.row(preview);
    // A phone hands over a copy of the whole folder, which can fill its
    // storage.
    let form = if can_save_files() {
        form.row(
            ui::setting(tr("data.import.maildir_row")).control(
                ui::button(Variant::Outline, tr("data.import.maildir"))
                    .disabled(move || {
                        picker.blocked() || maildrop.get() || target.with(Option::is_none)
                    })
                    .on_press(import_maildir),
            ),
        )
    } else {
        form
    };
    view()
        .child(ui::form_section(tr("data.import.title"), form))
        .child(dialog)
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
