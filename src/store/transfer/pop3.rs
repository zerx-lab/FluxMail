//! A POP3 inbox is the server's maildrop. Restore the root of a Maildir
//! into an explicitly confirmed local folder, separate from every other
//! folder of the backup. Retrying never chooses another destination.

use std::{collections::HashMap, path::Path};

use fluxmail_proto::{
    AccountId, EmailAddress, ImportCheck, ImportReport, MailImportSource, Mailbox, MailboxRole,
    Pop3MaildirInbox, ServerSettings,
};
use nsh_core::prelude::untracked;

use super::{Message, Store, disk, files, path_text, unexpected};
use crate::ui;

const CHANGED: Message = Message::Label("data.import.pop3.changed");

fn can_append(folder: &Mailbox) -> bool {
    folder.selectable && !folder.shared && folder.role == MailboxRole::Other
}

/// Offer an empty name first. A matching existing folder always needs a
/// separate, explicit choice, even if its name looks generated.
fn destinations(
    base: &str,
    folders: &[Mailbox],
    tree: &files::MaildirTree,
) -> Result<(Pop3MaildirInbox, Option<Pop3MaildirInbox>), Message> {
    let mut present = HashMap::new();
    for folder in folders {
        if let [name] = folder.path.as_slice() {
            present
                .entry(name.trim().to_lowercase())
                .and_modify(|value| *value = None)
                .or_insert(Some(folder));
        }
    }
    let mut existing = None;
    // At most one name per existing or incoming folder can be unavailable.
    let bound = present
        .len()
        .saturating_add(tree.occupied.len())
        .saturating_add(1);
    for suffix in 1..=bound {
        let name = if suffix == 1 {
            base.to_owned()
        } else {
            format!("{base} {suffix}")
        };
        let key = name.to_lowercase();
        if tree.occupied.contains(&key) {
            continue;
        }
        let candidate = Pop3MaildirInbox {
            name,
            mailbox: None,
            messages: tree.root,
        };
        let Some(folder) = present.get(&key) else {
            return Ok((candidate, existing));
        };
        if existing.is_none()
            && let Some(folder) = folder
            && can_append(folder)
            && let [name] = folder.path.as_slice()
            && name.trim() == name.as_str()
        {
            existing = Some(Pop3MaildirInbox {
                name: name.clone(),
                mailbox: Some(folder.id),
                messages: tree.root,
            });
        }
    }
    Err(CHANGED)
}

impl Store {
    pub(crate) fn pop3_import_account(self, account: AccountId) -> Option<EmailAddress> {
        self.accounts.with(|accounts| {
            accounts
                .iter()
                .find(|known| {
                    known.id == account && matches!(&known.settings, Some(ServerSettings::Pop3(_)))
                })
                .map(|known| known.address.clone())
        })
    }

    pub(super) fn valid_pop3_inbox(self, account: AccountId, inbox: &Pop3MaildirInbox) -> bool {
        self.pop3_import_account(account).is_some()
            && inbox
                .mailbox
                .and_then(|id| self.managed_folder(id))
                .is_some_and(|folder| {
                    folder.account == account
                        && can_append(&folder)
                        && matches!(folder.path.as_slice(), [name] if name == &inbox.name)
                })
    }

    pub(super) async fn import_tree(
        self,
        id: u64,
        path: &Path,
        account: AccountId,
        checks: Vec<ImportCheck>,
        local_inbox: &mut Option<Pop3MaildirInbox>,
    ) -> Result<Option<ImportReport>, Message> {
        let text = path_text(path)?;
        let path = path.to_owned();
        let tree = disk(move || files::inspect_maildir_tree(&path)).await?;
        self.update_transfer(id, |progress| progress.messages = Some(tree.total));
        let Some(address) =
            untracked(|| self.pop3_import_account(account)).filter(|_| tree.root > 0)
        else {
            if local_inbox.is_some() {
                return Err(CHANGED);
            }
            return self
                .import(
                    MailImportSource::MaildirTree {
                        account,
                        path: text,
                    },
                    checks,
                )
                .await
                .map(Some);
        };
        let Some(mut inbox) = self
            .confirm_inbox(account, &address, &tree, local_inbox.as_ref())
            .await?
        else {
            return Ok(None);
        };
        if !untracked(|| {
            self.pop3_import_account(account).as_ref() == Some(&address)
                && (inbox.mailbox.is_none() || self.valid_pop3_inbox(account, &inbox))
        }) {
            return Err(CHANGED);
        }
        let source = MailImportSource::Pop3MaildirTree {
            account,
            path: text,
            inbox: inbox.clone(),
        };
        let report = self
            .import(source, checks)
            .await
            .map_err(|error| match error {
                Message::Conflict | Message::NotFound => CHANGED,
                other => other,
            })?;
        let mailbox = report.local_inbox.ok_or_else(unexpected)?;
        if inbox.mailbox.is_some_and(|id| id != mailbox) {
            return Err(CHANGED);
        }
        inbox.mailbox = Some(mailbox);
        *local_inbox = Some(inbox);
        Ok(Some(report))
    }

    async fn confirm_inbox(
        self,
        account: AccountId,
        address: &EmailAddress,
        tree: &files::MaildirTree,
        previous: Option<&Pop3MaildirInbox>,
    ) -> Result<Option<Pop3MaildirInbox>, Message> {
        let title = nsh_core::t!("data.import.pop3.title", address = address.as_str());
        if let Some(previous) = previous {
            if !untracked(|| self.valid_pop3_inbox(account, previous))
                || tree.occupied.contains(&previous.name.to_lowercase())
            {
                return Err(CHANGED);
            }
            let mut inbox = previous.clone();
            inbox.messages = tree.root;
            let detail = nsh_core::t!(
                "data.import.pop3.resume",
                count = tree.root,
                folder = inbox.name.as_str()
            );
            return Ok(ui::confirm_text(title, detail, "data.import.retry.maildir")
                .await?
                .then_some(inbox));
        }
        let folders = untracked(|| self.account_folders(account));
        let (fresh, existing) =
            destinations(&nsh_core::t!("data.import.pop3.folder"), &folders, tree)?;
        if let Some(existing) = existing {
            let detail = nsh_core::t!(
                "data.import.pop3.choice",
                count = tree.root,
                folder = fresh.name.as_str(),
                existing = existing.name.as_str()
            );
            let choice = ui::choose_text(
                title,
                detail,
                [
                    ("create", "data.import.pop3.create"),
                    ("append", "data.import.pop3.append"),
                ],
            )
            .await?;
            return Ok(match choice.as_deref() {
                Some("create") => Some(fresh),
                Some("append") => Some(existing),
                _ => None,
            });
        }
        let detail = nsh_core::t!(
            "data.import.pop3.new",
            count = tree.root,
            folder = fresh.name.as_str()
        );
        Ok(ui::confirm_text(title, detail, "data.import.submit")
            .await?
            .then_some(fresh))
    }
}
