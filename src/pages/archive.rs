//! First-use archive destination picker, shared by the reader and selection bar.

use std::rc::Rc;

use fluxmail_proto::{AccountId, MailboxId, MailboxRole, MessageId};
use nsh_core::prelude::*;

use crate::{
    i18n::tr,
    store::{Message, Store, folders::archive_candidate, use_preferences},
    ui,
};

pub(super) fn picker(
    store: Store,
    open: Signal<Option<AccountId>>,
    busy: Signal<bool>,
    selection: impl Fn() -> Vec<(MessageId, MailboxId)> + Copy + 'static,
    archive: impl Fn(MailboxId) + Copy + 'static,
) -> impl IntoElement {
    let owner = Owner::current();
    let prefs = use_preferences();
    dynamic(move || {
        let account = open.get()?;
        let original = Rc::new(untracked(selection));
        let sources = Rc::clone(&original);
        let new_name = computed(move || {
            let folders = store.account_folders(account);
            let base = nsh_core::t!("mailbox.archive");
            let mut name = base.clone();
            let mut suffix = 2;
            while folders.iter().any(|f| {
                f.path.len() == 1
                    && f.path
                        .first()
                        .is_some_and(|s| s.eq_ignore_ascii_case(&name))
            }) {
                name = format!("{base} {suffix}");
                suffix += 1;
            }
            name
        });
        Some(ui::palette(
            tr("mail.archive.choose"),
            tr("mail.archive.hint"),
            tr("mail.reader.no_folders"),
            move || {
                let mut folders = store.account_folders(account);
                folders
                    .retain(|f| archive_candidate(f) && !sources.iter().any(|(_, id)| *id == f.id));
                folders.sort_unstable_by(|a, b| a.path.cmp(&b.path));
                let group = store.folder_account_address(account);
                let mut items: Vec<_> = folders
                    .into_iter()
                    .map(|f| ui::PaletteItem {
                        id: f.id.get().to_string(),
                        label: f.path.join(" / "),
                        group: group.clone(),
                        shortcut: None,
                        checked: false,
                    })
                    .collect();
                let name = new_name.get();
                items.push(ui::PaletteItem {
                    id: format!("create:{name}"),
                    label: nsh_core::t!("mail.archive.create", name = name.as_str()),
                    group,
                    shortcut: None,
                    checked: false,
                });
                items
            },
            move |key| {
                let original = Rc::clone(&original);
                let target = key.parse().ok().map(MailboxId::new);
                let new_name = key.strip_prefix("create:").map(str::to_owned);
                if busy.get_untracked() {
                    return;
                }
                busy.set(true);
                store.run_operation(async move {
                    let result = match (target, new_name) {
                        (Some(id), _) => Ok(id),
                        (_, Some(name)) => store.create_archive_folder(account, name).await,
                        _ => Err(Message::MailOperation),
                    };
                    if owner.is_live() {
                        busy.set(false);
                    }
                    let id = match result {
                        Ok(id) => id,
                        Err(error) => return store.report("notifications.message_action", error),
                    };
                    if !owner.is_live() || selection() != *original {
                        return;
                    }
                    if !store.managed_folder(id).is_some_and(|f| {
                        f.account == account
                            && (archive_candidate(&f) || f.role == MailboxRole::Archive)
                    }) {
                        return store
                            .report("notifications.message_action", Message::MailOperation);
                    }
                    prefs.set_archive_folder(account, Some(id));
                    archive(id);
                });
            },
            move || open.set(None),
        ))
    })
}
