//! Save only the selected local copies, in list order. The modal picker can
//! outlive a selection or a sync, so revalidate before creating any file.

use super::{MailList, Message, MessageId, Store};
use crate::{
    i18n::tr,
    store::ExportSource,
    ui::{self, Icon},
};
use fluxmail_proto::{ArchiveSource, MAX_ARCHIVE_SELECTION, OriginalScope};
use nsh_core::prelude::*;
use std::collections::HashSet;

fn selected(list: MailList) -> Vec<MessageId> {
    untracked(|| list.batch.messages(list).iter().map(|m| m.id).collect())
}

pub(super) fn menu(store: Store, list: MailList, owner: Owner) -> impl IntoElement {
    ui::submenu(
        Some(Icon::FileArchive),
        tr("mail.mbox.selection"),
        move || {
            [
                ("mail.mbox.local", ArchiveSource::LocalOnly),
                ("mail.mbox.online", ArchiveSource::FetchMissing),
            ]
            .map(|(label, source)| {
                ui::menu_item(None, tr(label), move || {
                    let ids = selected(list);
                    store.run_operation(async move {
                        if let Err(error) = save(store, list, owner, ids, source).await {
                            store.report("data.export.failed", error);
                        }
                    });
                })
                .disabled(move || store.transferring())
                .into_element()
            })
            .into()
        },
    )
}

async fn save(
    store: Store,
    list: MailList,
    owner: Owner,
    ids: Vec<MessageId>,
    source: ArchiveSource,
) -> Result<(), Message> {
    let changed = Message::Label("mail.mbox.changed");
    if ids.len() > MAX_ARCHIVE_SELECTION {
        return Err(Message::Label("mail.mbox.limit"));
    }
    if ids.is_empty() {
        return Err(changed);
    }
    let check = move || {
        owner.is_live() && list.batch.active.get_untracked() && !list.batch.busy.get_untracked()
    };
    let preview = store
        .mail_originals(OriginalScope::Selection(ids.clone()))
        .await?;
    if preview.len() != ids.len() || !check() || selected(list) != ids {
        return Err(changed);
    }
    let accounts = preview
        .iter()
        .map(|row| row.account)
        .collect::<HashSet<_>>()
        .len();
    let local = preview.iter().filter(|row| row.local).count();
    let missing = ids.len() - local;
    if local == 0 && source == ArchiveSource::LocalOnly {
        return Err(Message::Label("mail.mbox.none"));
    }
    let title = nsh_core::t!("mail.mbox.title", count = ids.len());
    if accounts > 1 || missing > 0 {
        let key = if accounts == 1 {
            "mail.mbox.review_one"
        } else {
            "mail.mbox.review"
        };
        let mut review = vec![nsh_core::t!(key, accounts = accounts, local = local)];
        if missing > 0 {
            let key = match (source, missing) {
                (ArchiveSource::LocalOnly, 1) => "mail.mbox.skip_one",
                (ArchiveSource::LocalOnly, _) => "mail.mbox.skip",
                (ArchiveSource::FetchMissing, 1) => "mail.mbox.fetch_one",
                (ArchiveSource::FetchMissing, _) => "mail.mbox.fetch",
            };
            review.push(nsh_core::t!(key, count = missing));
        }
        if !ui::confirm_text(title.clone(), review.join("\n\n"), "data.export.submit").await? {
            return Ok(());
        }
    }
    if !check() || selected(list) != ids {
        return Err(changed);
    }
    let Some(path) = file_dialog()
        .title(title.clone())
        .button_label(nsh_core::t!("data.export.submit"))
        .file_name("messages.mbox")
        .save_file()
        .await
        .map_err(Message::Unavailable)?
    else {
        return Ok(());
    };
    let current = store
        .mail_originals(OriginalScope::Selection(ids.clone()))
        .await?;
    if !check() || selected(list) != ids || current != preview {
        return Err(changed);
    }
    if store.transferring() {
        return Err(Message::Label("mail.mbox.busy"));
    }
    store.export_archive(ExportSource::Messages(ids), source, title.into(), path);
    Ok(())
}
