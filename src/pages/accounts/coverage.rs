//! Local coverage is a snapshot, not a server quota. Only pressing Download
//! asks the account's worker to load an older page of a particular folder.

use crate::{
    i18n::tr,
    pages::settings::folder_label,
    store::{Message, Store},
    ui::{self, ButtonSize, Icon, Variant},
};
use fluxmail_proto::{Account, MailboxId, SearchScope};
use nsh_core::prelude::*;

const PAGE: u32 = 50;
const ROW_HEIGHT: f32 = 52.0;

pub(super) fn dialog(
    store: Store,
    account: ReadSignal<Account>,
    close: impl Fn() + Copy + 'static,
) -> impl IntoElement {
    ui::defer_form_sync();
    let id = account.with_untracked(|a| a.id);
    let pending = computed(move || store.reading_history(id));
    let failure = signal(None::<Message>);
    let owner = Owner::current();
    let folders = computed(move || {
        let mut folders = store.account_folders(id);
        folders.retain(|folder| folder.has_older && folder.selectable);
        folders.sort_by(|a, b| a.path.cmp(&b.path).then(a.id.cmp(&b.id)));
        folders
    });
    let source = resource(
        move || Some((store.account_sync(id), store.mail_revision())),
        move |_, _| async move { store.local_mail_coverage(SearchScope::Account(id)).await },
    );
    let refresh = move || {
        failure.set(None);
        source.refetch();
    };
    let download = move |mailbox: MailboxId| {
        if pending.get_untracked().is_some()
            || !folders.with_untracked(|rows| rows.iter().any(|f| f.id == mailbox))
            || !account.with_untracked(|a| a.id == id && a.settings.is_some())
        {
            return;
        }
        failure.set(None);
        store.fetch_older(mailbox, PAGE, move |answer| {
            if !owner.is_live() {
                if let Err(problem) = answer {
                    store.report_older_failure(mailbox, problem);
                }
                return;
            }
            match answer {
                Ok(()) => source.refetch(),
                Err(error) => failure.set(Some(error)),
            }
        });
    };
    // As tall as its rows, up to the room the dialog has. A phone's sheet
    // gives the list what is left.
    let list = nsh_core::element::list(
        move || folders.with(Vec::len),
        move |at| {
            let row = computed(move || folders.with(|rows| rows.get(at.index()).cloned()));
            let label = move || row.with(|f| f.as_ref().map(folder_label).unwrap_or_default());
            view()
                .flex_row()
                .items_center()
                .min_h(px(ROW_HEIGHT))
                .gap_3()
                .px_5()
                .py_2()
                .child(
                    view()
                        .flex_1()
                        .min_w(px(0.0))
                        .child(ui::caption(label).truncate()),
                )
                .child(
                    ui::sized_icon_label_button(
                        Variant::Outline,
                        ButtonSize::Sm,
                        Icon::Download,
                        tr("accounts.history.download"),
                    )
                    .accessibility_label(move || {
                        Some(SharedString::from(nsh_core::t!(
                            "accounts.history.download_folder",
                            folder = label(),
                            count = PAGE
                        )))
                    })
                    .disabled(move || {
                        row.with(Option::is_none)
                            || pending.get().is_some()
                            || account.with(|a| a.settings.is_none())
                    })
                    .busy(move || {
                        pending
                            .get()
                            .is_some_and(|id| row.with(|f| f.as_ref().is_some_and(|f| f.id == id)))
                    })
                    .on_press(move || {
                        if let Some(folder) = row.get_untracked() {
                            download(folder.id);
                        }
                    }),
                )
        },
    )
    .keys(move || folders.with(|rows| rows.iter().map(|f| f.id.get()).collect::<Vec<_>>()))
    .estimated_item_size(px(ROW_HEIGHT))
    .test_id("account-older-folders")
    .h(move || ui::rows_height(folders.with(Vec::len), ROW_HEIGHT))
    .min_h(px(0.0))
    .style_when(ui::is_compact, |s| s.flex_1());
    let details = dynamic(move || {
        if source.error().is_some() {
            return ui::retry_state("accounts.history.failed", refresh).into_element();
        }
        let Some(held) = source.get() else {
            return ui::note(tr("mail.advanced.counting")).into_element();
        };
        view()
            .gap_2()
            .child(ui::caption(move || {
                held.last_sync.and_then(ui::message_date).map_or_else(
                    || nsh_core::t!("accounts.history.no_sync"),
                    |at| nsh_core::t!("accounts.history.last_sync", at = at.to_string()),
                )
            }))
            .child(ui::note(move || {
                nsh_core::t!(
                    "mail.advanced.counts",
                    messages = held.messages,
                    indexed = held.indexed,
                    originals = held.originals
                )
            }))
            .child(ui::note(move || {
                nsh_core::t!(
                    "accounts.history.records",
                    tasks = held.tasks,
                    expenses = held.expenses,
                    offline = held.offline_files
                )
            }))
            .into_element()
    });
    let body = view()
        .min_h(px(0.0))
        .style_when(ui::is_compact, |s| s.flex_1())
        .style_when(
            || !ui::is_compact(),
            |s| s.max_h(move || px((window().height.0 - 48.0).clamp(0.0, 530.0))),
        )
        .child(ui::dialog_header(tr("accounts.history.title"), close))
        .child(
            ui::dialog_body()
                .gap_3()
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .child(
                            view()
                                .flex_1()
                                .min_w(px(0.0))
                                .child(
                                    ui::caption(move || account.with(|a| a.address.to_string()))
                                        .truncate(),
                                )
                                .child(ui::accounts::status(
                                    move || account.with(|a| super::sync_status(store, a)),
                                    move || account.with(|a| super::sync_failed(store, a)),
                                )),
                        )
                        .child(
                            ui::icon_button(Icon::Refresh, "accounts.history.refresh")
                                .disabled(move || pending.get().is_some() || source.loading())
                                .on_press(refresh),
                        ),
                )
                .child(details)
                .child(ui::row_divider())
                .child(ui::note(move || {
                    if account.with(|a| a.settings.is_none()) {
                        nsh_core::t!("accounts.history.setup")
                    } else if folders.with(Vec::is_empty) {
                        nsh_core::t!("accounts.history.none")
                    } else {
                        nsh_core::t!("accounts.history.hint", count = PAGE)
                    }
                }))
                .child(super::guard::error_line(failure)),
        )
        .child(list);
    ui::modal(
        tr("accounts.history.title"),
        px(540.0),
        ui::ModalPlacement::Adaptive,
        close,
        body,
    )
}
