//! Folder management through the mail protocol. The shared mailbox list
//! changes only when the engine publishes a new snapshot.

use fluxmail_proto::{
    AccountId, Command, FailureKind, Mailbox, MailboxColor, MailboxId, MailboxRole, Query, Quota,
    Response, ServerSettings,
};

use super::{Message, Store, describe};

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct FolderSupport {
    pub(crate) configured: bool,
    pub(crate) subscriptions: bool,
    pub(crate) colors: bool,
    pub(crate) quota: bool,
    pub(crate) labels: bool,
}

impl FolderSupport {
    pub(crate) fn for_settings(settings: Option<&ServerSettings>) -> Self {
        use ServerSettings::{Gmail, Imap, Jmap, Pop3};
        Self {
            configured: settings.is_some(),
            subscriptions: matches!(settings, Some(Imap(_) | Jmap(_) | Pop3(_))),
            colors: matches!(settings, Some(Imap(_) | Gmail(_))),
            quota: matches!(settings, Some(Imap(_) | Jmap(_))),
            labels: matches!(settings, Some(Gmail(_))),
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct FolderActions {
    pub(crate) create_child: bool,
    pub(crate) rename: bool,
    pub(crate) delete: bool,
    pub(crate) empty: bool,
    pub(crate) mark_read: bool,
    pub(crate) subscribe: bool,
    pub(crate) color: bool,
}

impl Store {
    pub(crate) fn folder_support(self, account: AccountId) -> Option<FolderSupport> {
        self.accounts.with(|accounts| {
            accounts
                .iter()
                .find(|entry| entry.id == account)
                .map(|entry| FolderSupport::for_settings(entry.settings.as_ref()))
        })
    }

    pub(crate) fn folder_account_address(self, account: AccountId) -> String {
        self.accounts.with(|accounts| {
            accounts
                .iter()
                .find(|entry| entry.id == account)
                .map(|entry| entry.address.to_string())
                .unwrap_or_default()
        })
    }

    pub(crate) fn account_folders(self, account: AccountId) -> Vec<Mailbox> {
        self.mailboxes.with(|folders| {
            folders
                .iter()
                .filter(|folder| folder.account == account)
                .cloned()
                .collect()
        })
    }

    pub(crate) fn managed_folder(self, id: MailboxId) -> Option<Mailbox> {
        self.mailboxes
            .with(|folders| folders.iter().find(|folder| folder.id == id).cloned())
    }

    pub(crate) fn folder_selectable(self, id: MailboxId) -> bool {
        self.mailboxes.with(|folders| {
            folders
                .iter()
                .any(|folder| folder.id == id && folder.selectable)
        })
    }

    pub(crate) fn folder_actions(self, id: MailboxId) -> FolderActions {
        self.mailboxes.with(|folders| {
            let Some(folder) = folders.iter().find(|folder| folder.id == id) else {
                return FolderActions::default();
            };
            let support = self.folder_support(folder.account).unwrap_or_default();
            if !support.configured {
                return FolderActions::default();
            }
            let custom = folder.role == MailboxRole::Other;
            let admin = folder.rights.is_none_or(|rights| rights.admin);
            let mut has_children = false;
            let mut has_special_child = false;
            if custom && admin {
                for child in folders.iter().filter(|other| {
                    other.account == folder.account
                        && other.path.len() > folder.path.len()
                        && other.path.starts_with(&folder.path)
                }) {
                    has_children = true;
                    has_special_child |= child.role != MailboxRole::Other;
                }
            }
            let parent_known = folder.path.len() <= 1 || parent_of(folders, folder).is_some();
            FolderActions {
                create_child: admin && (!support.labels || custom),
                rename: custom && admin && parent_known && !has_special_child,
                delete: custom && admin && !has_children,
                empty: folder.role == MailboxRole::Trash
                    && folder.selectable
                    && folder.rights.is_none_or(|rights| rights.delete),
                mark_read: folder.selectable && folder.rights.is_none_or(|rights| rights.write),
                subscribe: support.subscriptions && (custom || !folder.subscribed),
                color: support.colors && admin && (!support.labels || custom),
            }
        })
    }

    pub(crate) async fn create_folder(
        self,
        account: AccountId,
        parent: Option<MailboxId>,
        name: String,
    ) -> Result<(), Message> {
        if parent.is_some_and(|id| !self.folder_actions(id).create_child) {
            return Err(protected());
        }
        self.send(Command::CreateMailbox {
            account,
            parent,
            name,
            role: None,
        })
        .await
    }

    pub(crate) async fn rename_folder(self, id: MailboxId, name: String) -> Result<(), Message> {
        if !self.folder_actions(id).rename {
            return Err(protected());
        }
        let parent = self.mailboxes.with(|folders| {
            folders
                .iter()
                .find(|folder| folder.id == id)
                .and_then(|folder| parent_of(folders, folder))
        });
        self.send(Command::RenameMailbox { id, parent, name }).await
    }

    pub(crate) async fn delete_folder(self, id: MailboxId) -> Result<(), Message> {
        if !self.folder_actions(id).delete {
            return Err(protected());
        }
        self.send(Command::DeleteMailbox { id }).await
    }

    pub(crate) async fn empty_trash(self, id: MailboxId) -> Result<(), Message> {
        if !self.folder_actions(id).empty {
            return Err(protected());
        }
        self.send(Command::EmptyMailbox { id }).await
    }

    pub(crate) async fn mark_folder_read(self, mailbox: MailboxId) -> Result<(), Message> {
        self.send(Command::MarkMailboxRead { mailbox }).await
    }

    pub(crate) async fn subscribe_folder(
        self,
        id: MailboxId,
        subscribed: bool,
    ) -> Result<(), Message> {
        if !self.folder_actions(id).subscribe {
            return Err(protected());
        }
        self.send(Command::SetSubscribed { id, subscribed }).await
    }

    pub(crate) async fn color_folder(
        self,
        mailbox: MailboxId,
        color: Option<MailboxColor>,
    ) -> Result<(), Message> {
        self.send(Command::SetMailboxColor { mailbox, color }).await
    }

    pub(crate) async fn folder_quota(
        self,
        account: AccountId,
    ) -> Result<Option<Vec<Quota>>, Message> {
        match self.query_raw(Query::Quota { account }).await {
            Ok(Response::Quota(quotas)) => Ok(Some(quotas)),
            Ok(_) => Err(Message::MailOperation),
            Err(error) if error.kind == FailureKind::Unsupported => Ok(None),
            Err(error) => Err(describe(&error)),
        }
    }
}

pub(crate) fn visible_in_sidebar(folder: &Mailbox) -> bool {
    folder.selectable && (folder.subscribed || folder.role != MailboxRole::Other)
}

fn parent_of(folders: &[Mailbox], folder: &Mailbox) -> Option<MailboxId> {
    let (_, path) = folder.path.split_last()?;
    folders
        .iter()
        .find(|entry| entry.account == folder.account && entry.path == path)
        .map(|entry| entry.id)
}

fn protected() -> Message {
    Message::Label("mailbox.manage.protected")
}
