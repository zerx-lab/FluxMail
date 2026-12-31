//! Moving private notes, receipts and local actions separately from settings.

mod clipboard;

use fluxmail_proto::{
    AccountId, Bytes, RecordArchive, RecordImport, RecordStateCounts, TransferDelegate,
};
use nsh_core::{file_dialog::FileFilter, prelude::*};

use super::Picker;
use crate::{
    i18n::tr,
    store::{Message, Store},
    ui::{self, ButtonSize, Variant, reader::can_save_files},
};

fn file_filter() -> FileFilter {
    FileFilter::new(nsh_core::t!("data.records.format"), ["json"])
}

pub(super) fn section(store: Store) -> impl IntoElement {
    let picker = Picker::new(store);
    let copies = clipboard::Copies::new(store);
    ui::section(
        tr("data.records.title"),
        view()
            .gap_3()
            .child(ui::note(tr("data.records.hint")))
            .child(
                view()
                    .flex_row()
                    .flex_wrap()
                    .gap_2()
                    .items_center()
                    .child(dynamic(move || {
                        let accounts = store.accounts();
                        if accounts.is_empty() {
                            return None;
                        }
                        let file = can_save_files();
                        let key = if file {
                            "data.records.save"
                        } else {
                            "data.records.copy.open"
                        };
                        let trigger = ui::menu_button(ButtonSize::Md, tr(key), tr(key));
                        Some(ui::menu(trigger, true).children(accounts.into_iter().map(
                            move |account| {
                                let epoch = store.sender_epoch(account.id);
                                let address = account.address.to_string();
                                let label = address.clone();
                                ui::menu_item(
                                    None,
                                    move || label.clone(),
                                    move || {
                                        if file {
                                            picker.run(save(
                                                store,
                                                account.id,
                                                epoch,
                                                address.clone(),
                                            ));
                                        } else {
                                            picker.run(copies.choose(
                                                account.id,
                                                epoch,
                                                address.clone(),
                                            ));
                                        }
                                    },
                                )
                                .disabled(move || picker.blocked())
                            },
                        )))
                    }))
                    .child(
                        ui::button(Variant::Outline, tr("data.records.open"))
                            .disabled(move || picker.blocked())
                            .on_press(move || picker.run(restore(store))),
                    )
                    .child(
                        ui::button(Variant::Outline, tr("data.records.paste.open"))
                            .disabled(move || picker.blocked())
                            .on_press(move || picker.run(paste(store))),
                    ),
            )
            .child(copies.controls(picker))
            .child(picker.feedback()),
    )
}

fn check(archive: &RecordArchive) -> Result<(), Message> {
    if archive.written == 0 {
        return Err(Message::Label(if archive.parked > 0 {
            "data.records.parked_only"
        } else if archive.skipped == 0 {
            "data.records.empty"
        } else {
            "data.records.unlinked"
        }));
    }
    Ok(())
}

async fn save(
    store: Store,
    account: AccountId,
    epoch: u64,
    address: String,
) -> Result<(), Message> {
    let archive = store.record_archive(account, epoch).await?;
    check(&archive)?;
    if !ui::confirm_text(
        nsh_core::t!("data.records.export_title", address = address),
        export_text(&archive),
        "data.records.choose_save",
    )
    .await?
    {
        return Ok(());
    }
    let path = file_dialog()
        .title(nsh_core::t!("data.records.save"))
        .button_label(nsh_core::t!("data.backup.submit"))
        .file_name("fluxmail-records.json")
        .filter(file_filter())
        .save_file()
        .await
        .map_err(Message::Unavailable)?;
    if let Some(path) = path {
        store.save_record_archive(account, epoch, path, archive);
    }
    Ok(())
}

pub(super) fn state_counts(counts: RecordStateCounts) -> String {
    nsh_core::t!(
        "data.records.state.counts",
        aside = counts.set_aside,
        snoozed = counts.snoozed,
        replies = counts.reply_reminders
    )
}

fn destination(delegate: Option<&TransferDelegate>) -> Option<String> {
    Some(match delegate? {
        TransferDelegate::Graph(address) => {
            nsh_core::t!("compose.mailbox.shared", address = address.as_str())
        }
        TransferDelegate::Jmap(raw) => {
            let id = crate::mail_security::clean_invisible_text(raw).replace(char::is_control, " ");
            nsh_core::t!("compose.mailbox.jmap", id = id)
        }
    })
}

fn export_text(archive: &RecordArchive) -> String {
    let mut lines = Vec::from_iter(destination(archive.delegate.as_ref()));
    if archive.states != RecordStateCounts::default() {
        lines.push(state_counts(archive.states));
    }
    if archive.parked > 0 {
        lines.push(nsh_core::t!("data.records.parked", count = archive.parked));
    }
    lines.push(nsh_core::t!(
        "data.records.export_detail",
        written = archive.written,
        skipped = archive.skipped
    ));
    lines.join("\n")
}

pub(super) fn unavailable_recipients(count: u32) -> String {
    let key = if count == 1 {
        "data.records.state.unverified_one"
    } else {
        "data.records.state.unverified"
    };
    nsh_core::t!(key, count = count)
}

fn preview_text(plan: &RecordImport) -> String {
    let review = nsh_core::t!(
        "data.records.preview",
        tasks = plan.additions.iter().filter(|a| a.task).count(),
        expenses = plan.additions.iter().filter(|a| a.expense).count(),
        reminders = plan.additions.iter().filter(|a| a.reminder).count()
    );
    let skipped = nsh_core::t!(
        "data.records.skipped",
        kept = plan.kept,
        unmatched = plan.unmatched,
        expired = plan.expired_reminders
    );
    let mut lines = Vec::from_iter(destination(plan.delegate.as_ref()));
    lines.push(review);
    let counts = RecordStateCounts::of(plan.additions.iter().map(|a| a.state.clone()));
    if counts != RecordStateCounts::default() {
        lines.push(state_counts(counts));
    }
    lines.push(skipped);
    if plan.answered > 0 {
        let key = if plan.answered == 1 {
            "data.records.state.answered_one"
        } else {
            "data.records.state.answered"
        };
        lines.push(nsh_core::t!(key, count = plan.answered));
    }
    if plan.outside_sent > 0 {
        let key = if plan.outside_sent == 1 {
            "data.records.state.outside_sent_one"
        } else {
            "data.records.state.outside_sent"
        };
        lines.push(nsh_core::t!(key, count = plan.outside_sent));
    }
    if plan.unverified_recipients > 0 {
        lines.push(unavailable_recipients(plan.unverified_recipients));
    }
    lines.join("\n")
}

async fn restore(store: Store) -> Result<(), Message> {
    let picked = file_dialog()
        .title(nsh_core::t!("data.records.open"))
        .button_label(nsh_core::t!("data.restore.choose"))
        .filter(file_filter())
        .open_file()
        .await
        .map_err(Message::Unavailable)?;
    if let Some(path) = picked {
        // Keep the selected bytes through confirmation. Never re-open the
        // path afterwards: it may have changed or been a temporary copy.
        let (data, plan) = store.open_record_archive(path).await?;
        review(store, data, plan).await?;
    }
    Ok(())
}

async fn paste(store: Store) -> Result<(), Message> {
    // Only an explicit paste reads the clipboard, and only once. The user
    // can copy something else while considering the preview.
    let (data, plan) = store.pasted_records(clipboard_text().await).await?;
    review(store, data, plan).await
}

async fn review(store: Store, data: Bytes, plan: RecordImport) -> Result<(), Message> {
    if plan.account.is_none() {
        let mut lines = Vec::from_iter(destination(plan.delegate.as_ref()));
        lines.push(nsh_core::t!(
            "data.records.no_account",
            address = plan.address.to_string()
        ));
        return Err(Message::Invalid(lines.join("\n")));
    }
    if plan.additions.is_empty()
        || ui::confirm_text(
            nsh_core::t!(
                "data.records.import_title",
                address = plan.address.to_string()
            ),
            preview_text(&plan),
            "data.records.confirm",
        )
        .await?
    {
        store.import_records(data, plan);
    }
    Ok(())
}
