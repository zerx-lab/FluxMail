//! Folder management through the mail protocol. The shared mailbox list
//! changes only when the engine publishes a new snapshot.

use fluxmail_proto::{
    AccountId, Command, Event, FailureKind, Mailbox, MailboxColor, MailboxId, MailboxRole,
    MessageScope, Query, Quota, Response, ServerSettings,
};

use super::{Message, Store, describe, mail::mail_failure};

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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ArchiveTarget {
    #[default]
    Unavailable,
    Already,
    Choose(AccountId),
    Move(MailboxId),
}

pub(crate) fn archive_candidate(folder: &Mailbox) -> bool {
    folder.can_be_archive()
}

/// A device preference never changes the server's special-use roles.
/// Recheck the account, role and ACL every time the folder snapshot changes.
pub(crate) fn archive_target(
    folders: &[Mailbox],
    source: &Mailbox,
    preferred: Option<MailboxId>,
) -> ArchiveTarget {
    let account = source.account;
    let own = |folder: &&Mailbox| folder.account == account;
    let target = preferred
        .and_then(|id| {
            folders
                .iter()
                .filter(own)
                .find(|f| f.id == id && archive_candidate(f))
        })
        .or_else(|| {
            folders.iter().filter(own).find(|f| {
                f.role == MailboxRole::Archive && f.selectable && f.rights.is_none_or(|r| r.insert)
            })
        });
    if source.role == MailboxRole::Archive || target.is_some_and(|f| f.id == source.id) {
        return ArchiveTarget::Already;
    }
    if !source.selectable || !source.rights.is_none_or(|r| r.read && r.delete) {
        return ArchiveTarget::Unavailable;
    }
    if let Some(folder) = target {
        return ArchiveTarget::Move(folder.id);
    }
    // Moving a custom Gmail label to All Mail would remove that label,
    // not the Inbox label. Only offer this shortcut in the inbox.
    if let Some(all) = folders
        .iter()
        .filter(own)
        .find(|f| f.role == MailboxRole::All)
    {
        return match source.role {
            MailboxRole::All => ArchiveTarget::Already,
            MailboxRole::Inbox if all.selectable && all.rights.is_none_or(|r| r.insert) => {
                ArchiveTarget::Move(all.id)
            }
            _ => ArchiveTarget::Unavailable,
        };
    }
    ArchiveTarget::Choose(account)
}

/// Whether a folder of `role` holds mail the person reads as it comes in,
/// which "mark all as read" is for; not what they wrote or put away.
pub(crate) fn holds_incoming(role: MailboxRole) -> bool {
    !matches!(
        role,
        MailboxRole::Drafts | MailboxRole::Sent | MailboxRole::Scheduled | MailboxRole::Archive
    )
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

    pub(crate) fn folder_account(self, id: MailboxId) -> Option<AccountId> {
        self.mailboxes.with(|folders| {
            folders
                .iter()
                .find(|folder| folder.id == id)
                .map(|folder| folder.account)
        })
    }

    pub(crate) fn first_visible_folder(self, account: AccountId) -> Option<MailboxId> {
        self.mailboxes.with(|folders| {
            folders
                .iter()
                .filter(|folder| folder.account == account && visible_in_sidebar(folder))
                .min_by_key(|folder| {
                    (
                        crate::nav::folder_sort_rank(folder),
                        &folder.path,
                        folder.id,
                    )
                })
                .map(|folder| folder.id)
        })
    }

    pub(crate) fn inbox_unread(self, account: AccountId) -> u32 {
        self.mailboxes.with(|folders| {
            folders
                .iter()
                .filter(|folder| folder.account == account && folder.role == MailboxRole::Inbox)
                .fold(0_u32, |sum, folder| sum.saturating_add(folder.unread))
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
                mark_read: folder.selectable
                    && holds_incoming(folder.role)
                    && folder.rights.is_none_or(|rights| rights.write),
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
        .map_err(|message| match message {
            Message::Conflict => Message::Label("mailbox.manage.name_taken"),
            message => message,
        })
    }

    /// CreateMailbox acknowledges the command without returning an ID.
    /// Register first: its local snapshot can arrive before the acknowledgement.
    pub(crate) async fn create_archive_folder(
        self,
        account: AccountId,
        name: String,
    ) -> Result<MailboxId, Message> {
        let (send, recv) = async_channel::bounded(1);
        let path = [name.clone()];
        let listener = self.subscribe_events(move |event| {
            if let Event::MailboxesChanged {
                account: owner,
                mailboxes,
            } = event
                && *owner == account
                && let Some(folder) = mailboxes.iter().find(|f| f.path == path)
                && send.try_send(folder.id).is_ok()
            {
                // Later snapshots must not replace the first matching ID.
                send.close();
            }
        });
        let result = match self.create_folder(account, None, name).await {
            Ok(()) => {
                if recv.is_empty() {
                    let deadline = recv.clone();
                    nsh_core::prelude::set_timeout(std::time::Duration::from_secs(5), move || {
                        deadline.close();
                    });
                }
                recv.recv().await.map_err(|_| Message::MailOperation)
            }
            Err(error) => Err(error),
        };
        self.unsubscribe_event(listener);
        result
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
        self.send(Command::RenameMailbox { id, parent, name })
            .await
            .map_err(|message| match message {
                Message::Conflict => Message::Label("mailbox.manage.rename_conflict"),
                message => mail_failure(message),
            })
    }

    pub(crate) async fn delete_folder(self, id: MailboxId) -> Result<(), Message> {
        if !self.folder_actions(id).delete {
            return Err(protected());
        }
        self.send(Command::DeleteMailbox { id })
            .await
            .map_err(mail_failure)
    }

    pub(crate) async fn empty_trash(self, id: MailboxId) -> Result<(), Message> {
        if !self.folder_actions(id).empty {
            return Err(protected());
        }
        self.send(Command::EmptyMailbox { id })
            .await
            .map_err(mail_failure)
    }

    /// The unread messages of `scope` as its folders count them (tracked).
    /// `None` for a view across folders, which keeps no count of its own.
    pub(crate) fn scope_unread(self, scope: MessageScope) -> Option<u32> {
        let counted = move |folder: &Mailbox| match scope {
            MessageScope::Mailbox(id) => Some(folder.id == id),
            MessageScope::Role(role) => Some(folder.role == role && folder.selectable),
            MessageScope::Gmail { .. } | MessageScope::View(_) => None,
        };
        self.mailboxes.with(|folders| {
            folders.iter().try_fold(0_u32, |sum, folder| {
                Some(if counted(folder)? {
                    sum.saturating_add(folder.unread)
                } else {
                    sum
                })
            })
        })
    }

    /// Whether "mark all as read" on `scope` has something to do (tracked):
    /// a folder its account and rights let be marked, or a role, holding
    /// unread mail by its count; a view across folders always, as it keeps
    /// no count.
    pub(crate) fn can_mark_all_read(self, scope: MessageScope) -> bool {
        let offered = match scope {
            MessageScope::Mailbox(id) => self.folder_actions(id).mark_read,
            MessageScope::Role(role) => holds_incoming(role),
            MessageScope::Gmail { view, .. } => view != fluxmail_proto::GmailView::Archive,
            MessageScope::View(_) => true,
        };
        if !offered {
            return false;
        }
        self.scope_unread(scope).is_none_or(|unread| unread > 0)
    }

    /// The inboxes of `account`: where its unread badge counts.
    pub(crate) fn account_inboxes(self, account: AccountId) -> Vec<MailboxId> {
        self.mailboxes.with(|folders| {
            folders
                .iter()
                .filter(|folder| {
                    folder.account == account
                        && folder.role == MailboxRole::Inbox
                        && folder.selectable
                })
                .map(|folder| folder.id)
                .collect()
        })
    }

    /// Marks every message of `scope` read; a single folder only when its
    /// account and rights allow it.
    pub(crate) async fn mark_all_read(self, scope: MessageScope) -> Result<(), Message> {
        if let MessageScope::Mailbox(id) = scope
            && !self.folder_actions(id).mark_read
        {
            return Err(protected());
        }
        self.send(Command::MarkAllRead { scope }).await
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
