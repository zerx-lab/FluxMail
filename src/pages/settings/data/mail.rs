//! Export and import of a folder's or a whole account's mail.

use std::path::PathBuf;

use fluxmail_proto::{AccountId, ArchiveFormat, ExportFilter, ExportSource, MailboxId};
use jiff::{Timestamp, civil::Date};
use nsh_core::prelude::*;

use super::{Picker, folder_label, period::Period, status};
use crate::{
    i18n::tr,
    mail_security::sanitize_filename,
    nav::folder_sort_rank,
    picked_file::PickedFile,
    store::{ImportSource, MailExport, Message, Store},
    ui::{self, Variant, reader::can_save_files},
};

/// What an export reads and an import fills.
#[derive(Clone, PartialEq)]
pub(super) enum Target {
    Folder { id: MailboxId, name: SharedString },
    Account { id: AccountId, name: SharedString },
}

/// What an export reads, and its name.
type Source = (ExportSource, SharedString);

impl Target {
    pub(super) fn source(self) -> Source {
        match self {
            Self::Folder { id, name } => (ExportSource::Mailbox(id), name),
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
    let account = computed(move || {
        accounts.with(|accounts| {
            picked_account
                .get()
                .and_then(|id| accounts.iter().find(|(known, _)| *known == id))
                .or_else(|| accounts.first())
                .cloned()
        })
    });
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
    let target = computed(move || {
        let (id, name) = account.get()?;
        let folder = picked_folder.get().and_then(|picked| {
            folders.with(|folders| folders.iter().find(|(known, _)| *known == picked).cloned())
        });
        Some(match folder {
            Some((id, name)) => Target::Folder { id, name },
            None => Target::Account { id, name },
        })
    });
    let account_row = move || {
        ui::setting(tr("data.mail.account")).field(dynamic(move || {
            let trigger = ui::dropdown_field_trigger(
                move || account.get().map(|(_, name)| name).unwrap_or_default(),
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
                        _ => nsh_core::t!("data.mail.all_folders").into(),
                    })
                },
                tr("data.mail.folder"),
                || true,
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
        store.managed_folder(mailbox).map(|folder| Target::Folder {
            id: mailbox,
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
        .child(ui::form_section(tr("data.export.title"), export))
        .child(import_form(store, picker, target))
        .child(picker.feedback())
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
    let export = move || {
        let Some((source, name)) = source.get_untracked() else {
            return;
        };
        let picked = matches!(source, ExportSource::Messages(_));
        let filter = if picked {
            Ok(ExportFilter::default())
        } else {
            filter()
        };
        let (format, server) = (format.get_untracked(), !picked && server.get_untracked());
        picker.run(async move {
            let export = MailExport {
                source,
                filter: filter?,
                format,
                server,
            };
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
                store.export_mail(export, name, to);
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
        );
    let button = move |variant| {
        ui::button(variant, tr("data.export.open"))
            .disabled(move || picker.blocked() || source.with(Option::is_none))
            .on_press(export)
            .into_element()
    };
    (form, button)
}

fn import_form(store: Store, picker: Picker, target: Memo<Option<Target>>) -> impl IntoElement {
    let folder = move || target.with(|target| matches!(target, Some(Target::Folder { .. })));
    let import_files = move || {
        let Some(Target::Folder { id, name }) = target.get_untracked() else {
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
                store.import_mail(ImportSource::Files { files, mailbox: id }, name);
            }
            Ok(())
        });
    };
    let import_maildir = move || {
        let Some(target) = target.get_untracked() else {
            return;
        };
        picker.run(async move {
            if let Some(path) = pick_folder("data.import.title", "data.import.submit").await? {
                match target {
                    Target::Folder { id, name } => {
                        store.import_mail(ImportSource::Maildir { path, mailbox: id }, name);
                    }
                    Target::Account { id, name } => {
                        store.import_mail(ImportSource::MaildirTree { path, account: id }, name);
                    }
                }
            }
            Ok(())
        });
    };
    let form = ui::form().row(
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
                    .disabled(move || picker.blocked() || !folder())
                    .on_press(import_files),
            ),
    );
    // A phone hands over a copy of the whole folder, which can fill its
    // storage.
    let form = if can_save_files() {
        form.row(
            ui::setting(tr("data.import.maildir_row")).control(
                ui::button(Variant::Outline, tr("data.import.maildir"))
                    .disabled(move || picker.blocked() || target.with(Option::is_none))
                    .on_press(import_maildir),
            ),
        )
    } else {
        form
    };
    ui::form_section(tr("data.import.title"), form)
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
