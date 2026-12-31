//! Importing a Maildir.
//!
//! The host reads a Maildir a message at a time, into chunks stored as
//! [`import_messages`](Engine::import_messages) stores them.

#[cfg(test)]
mod tests;

use std::collections::BTreeMap;

use fluxmail_proto::{AccountId, MailboxId, MailboxRole, Pop3MaildirInbox, ServerSettings};

use super::maildir::{self, CUR, NEW, TMP};
use super::{MAX_IMPORT_MESSAGE, Tally, import_target, mbox};
use crate::driver::Placement;
use crate::engine::Engine;
use crate::engine::folders::folder_name;
use crate::engine::place::{account_settings, announce_mailboxes, role_mailbox};
use crate::{Error, FileError, FileErrorKind, Storage};

impl Engine {
    /// Stores the messages of the Maildir at `path` in `mailbox`.
    pub(in crate::engine) fn import_maildir(
        &self,
        mailbox: MailboxId,
        path: &str,
    ) -> Result<(), Error> {
        self.import_maildir_with(mailbox, path, Tally::default())
    }

    pub(super) fn import_maildir_with(
        &self,
        mailbox: MailboxId,
        path: &str,
        mut tally: Tally,
    ) -> Result<(), Error> {
        let account = import_target(&*self.shared.lock()?, mailbox)?.0;
        let done = self.store_maildir(mailbox, path, &mut tally);
        self.conclude_import(account, Some(mailbox), tally, done)
    }

    fn store_maildir(
        &self,
        mailbox: MailboxId,
        path: &str,
        tally: &mut Tally,
    ) -> Result<(), Error> {
        let found = self.maildir_files(path)?.ok_or_else(|| {
            Error::InvalidTransfer(
                "the directory is not a Maildir: it has no cur or new".to_owned(),
            )
        })?;
        self.store_maildir_files(mailbox, found, tally)
    }

    fn store_maildir_files(
        &self,
        mailbox: MailboxId,
        found: Vec<MaildirFile>,
        tally: &mut Tally,
    ) -> Result<(), Error> {
        let (account, placement) = import_target(&*self.shared.lock()?, mailbox)?;
        if tally.local_inbox.is_some() && placement != Placement::Local {
            return Err(Error::InvalidTransfer(
                "the POP3 account changed".to_owned(),
            ));
        }
        if found.is_empty() {
            return Err(Error::InvalidTransfer(
                "the Maildir holds no message".to_owned(),
            ));
        }
        let files = &*self.shared.files;
        let messages = found.into_iter().map(|found| {
            // Mail programs keep a Maildir's lines in LF.
            let raw = mbox::with_crlf(files.read(&found.path)?);
            mbox::check_message(&raw)?;
            Ok(mbox::Imported {
                raw,
                flags: maildir::flags_of(&found.name, found.directory),
            })
        });
        self.import_stream(account, mailbox, placement, messages, tally)
    }

    /// Stores a Maildir++ tree: the root in the account's inbox, each
    /// `.Parent.Child` folder in the folder of that path, which is made when
    /// the account lacks it.
    pub(in crate::engine) fn import_maildir_tree(
        &self,
        account: AccountId,
        path: &str,
    ) -> Result<(), Error> {
        self.import_maildir_tree_with(account, path, None, Tally::default())
    }

    pub(super) fn import_maildir_tree_with(
        &self,
        account: AccountId,
        path: &str,
        local: Option<Pop3MaildirInbox>,
        mut tally: Tally,
    ) -> Result<(), Error> {
        let done = self.store_maildir_tree(account, path, local, &mut tally);
        self.conclude_import(account, None, tally, done)
    }

    fn store_maildir_tree(
        &self,
        account: AccountId,
        path: &str,
        local: Option<Pop3MaildirInbox>,
        tally: &mut Tally,
    ) -> Result<(), Error> {
        let files = &*self.shared.files;
        // Check every subdirectory with mail before writing the inbox.
        // A bad or ambiguous name must not silently drop or merge folders.
        let mut folders = BTreeMap::new();
        for entry in files.list(path)? {
            if !entry.is_dir || matches!(entry.name.as_str(), CUR | NEW | TMP) {
                continue;
            }
            let dir = files.join(path, &entry.name);
            if self
                .maildir_files(&dir)?
                .is_none_or(|found| found.is_empty())
            {
                continue;
            }
            let folder = maildir::folder_of_dir(&entry.name).ok_or_else(|| {
                Error::InvalidTransfer("invalid Maildir++ folder name".to_owned())
            })?;
            if folders.insert(folder, dir).is_some() {
                return Err(Error::InvalidTransfer(
                    "ambiguous Maildir++ folder names".to_owned(),
                ));
            }
        }
        let root = self.maildir_files(path)?.unwrap_or_default();
        if root.is_empty() && folders.is_empty() {
            return Err(Error::InvalidTransfer(
                "the Maildir tree holds no message".to_owned(),
            ));
        }
        if let Some(local) = local {
            let key = local.name.to_lowercase();
            if local.messages == 0
                || u32::try_from(root.len()) != Ok(local.messages)
                || folders.keys().any(|path| {
                    path.first()
                        .is_some_and(|name| name.trim().to_lowercase() == key)
                })
            {
                return Err(Error::InvalidTransfer(
                    "the Maildir changed after confirmation".to_owned(),
                ));
            }
            let inbox = self.pop3_import_inbox(account, local)?;
            tally.local_inbox = Some(inbox);
            self.store_maildir_files(inbox, root, tally)?;
        } else if !root.is_empty() {
            let inbox = role_mailbox(&*self.shared.lock()?, account, MailboxRole::Inbox)?;
            self.store_maildir_files(inbox, root, tally)?;
        }
        for (folder, dir) in folders {
            let mailbox = if let Some(inbox) = tally.local_inbox {
                self.pop3_import_folder(account, &folder, inbox)?
            } else {
                self.ensure_folder(account, &folder)?
            };
            self.store_maildir(mailbox, &dir, tally)?;
        }
        Ok(())
    }

    /// Child folders of a confirmed POP3 restore stay local, even if the
    /// account's settings changed while reading an earlier folder.
    fn pop3_import_folder(
        &self,
        account: AccountId,
        folder: &[String],
        inbox: MailboxId,
    ) -> Result<MailboxId, Error> {
        let mut storage = self.shared.lock()?;
        if !matches!(
            account_settings(&*storage, account)?,
            ServerSettings::Pop3(_)
        ) {
            return Err(Error::InvalidTransfer("expected a POP3 account".to_owned()));
        }
        let existing = storage.mailboxes(Some(account))?;
        let mut path = Vec::new();
        let mut destination = None;
        for part in folder {
            if folder_name(part)? != part.as_str() {
                return Err(Error::InvalidMailboxName);
            }
            path.push(part.clone());
            let mut found = existing.iter().filter(|row| row.mailbox.path == path);
            let id = match (found.next(), found.next()) {
                (Some(row), None)
                    if row.local && row.mailbox.selectable && row.mailbox.id != inbox =>
                {
                    row.mailbox.id
                }
                (None, _) => {
                    let created =
                        storage.create_local_mailbox(account, path.clone(), MailboxRole::Other)?;
                    announce_mailboxes(&mut storage, account)?;
                    created.mailbox.id
                }
                _ => {
                    return Err(Error::InvalidTransfer(
                        "invalid local Maildir folder".to_owned(),
                    ));
                }
            };
            destination = Some(id);
        }
        destination.ok_or(Error::InvalidMailboxName)
    }

    /// Check and create under the same lock. A folder created by another
    /// operation after confirmation is never treated as permission to append.
    fn pop3_import_inbox(
        &self,
        account: AccountId,
        target: Pop3MaildirInbox,
    ) -> Result<MailboxId, Error> {
        let mut storage = self.shared.lock()?;
        if !matches!(
            account_settings(&*storage, account)?,
            ServerSettings::Pop3(_)
        ) {
            return Err(Error::InvalidTransfer("expected a POP3 account".to_owned()));
        }
        if folder_name(&target.name)? != target.name.as_str() {
            return Err(Error::InvalidMailboxName);
        }
        let key = target.name.to_lowercase();
        let folders = storage.mailboxes(Some(account))?;
        let mut matches = folders.iter().filter(
            |row| matches!(row.mailbox.path.as_slice(), [name] if name.to_lowercase() == key),
        );
        match (target.mailbox, matches.next(), matches.next()) {
            (Some(id), Some(row), None)
                if row.mailbox.id == id
                    && row.local
                    && row.mailbox.selectable
                    && row.mailbox.role == MailboxRole::Other
                    && row.mailbox.path.first() == Some(&target.name) =>
            {
                Ok(id)
            }
            (None, None, None) => {
                let created =
                    storage.create_local_mailbox(account, vec![target.name], MailboxRole::Other)?;
                announce_mailboxes(&mut storage, account)?;
                Ok(created.mailbox.id)
            }
            (Some(id), _, _) => Err(Error::MailboxNotFound(id)),
            (None, _, _) => Err(Error::MailboxExists(target.name)),
        }
    }

    /// The messages of a Maildir, `cur` then `new`, by name; every one
    /// checked against the size limit before any is read. `None` when the
    /// directory has neither `cur` nor `new`.
    fn maildir_files(&self, path: &str) -> Result<Option<Vec<MaildirFile>>, Error> {
        let files = &*self.shared.files;
        let mut found = Vec::new();
        let mut is_maildir = false;
        for directory in [CUR, NEW] {
            let dir = files.join(path, directory);
            let mut entries = match files.list(&dir) {
                Ok(entries) => entries,
                Err(FileError {
                    kind: FileErrorKind::NotFound,
                    ..
                }) => continue,
                Err(error) => return Err(error.into()),
            };
            is_maildir = true;
            entries.sort_by(|a, b| a.name.cmp(&b.name));
            for entry in entries {
                // Maildir readers skip names that start with a dot.
                if entry.is_dir || entry.name.starts_with('.') {
                    continue;
                }
                if entry.size > MAX_IMPORT_MESSAGE {
                    return Err(Error::TooLarge {
                        size: entry.size,
                        limit: MAX_IMPORT_MESSAGE,
                    });
                }
                found.push(MaildirFile {
                    path: files.join(&dir, &entry.name),
                    name: entry.name,
                    directory,
                });
            }
        }
        Ok(is_maildir.then_some(found))
    }

    /// The account's folder at `path` below its folders (or below its
    /// inbox, as a Maildir++ tree of an IMAP server's hierarchy writes it),
    /// made, with the folders above it, when it is not there.
    fn ensure_folder(&self, account: AccountId, folder: &[String]) -> Result<MailboxId, Error> {
        let mut parent: Option<MailboxId> = None;
        for depth in 1..=folder.len() {
            let Some(wanted) = folder.get(..depth) else {
                break;
            };
            let existing = {
                let storage = self.shared.lock()?;
                find_folder(&*storage, account, wanted)?
            };
            parent = Some(match existing {
                Some(id) => id,
                None => {
                    let Some(name) = wanted.last() else {
                        break;
                    };
                    self.create_mailbox(account, parent, name, None)?;
                    let storage = self.shared.lock()?;
                    find_folder(&*storage, account, wanted)?
                        .ok_or_else(|| Error::InvalidTransfer(format!("cannot make {name}")))?
                }
            });
        }
        parent.ok_or_else(|| Error::InvalidTransfer("a folder has no name".to_owned()))
    }
}

/// The account's folder whose path is `path`, or lies below its inbox as
/// `path` does.
fn find_folder(
    storage: &dyn Storage,
    account: AccountId,
    path: &[String],
) -> Result<Option<MailboxId>, Error> {
    let all = storage.mailboxes(Some(account))?;
    let inbox = all
        .iter()
        .find(|stored| stored.mailbox.role == MailboxRole::Inbox)
        .map(|stored| stored.mailbox.path.clone())
        .unwrap_or_default();
    let below_inbox: Vec<String> = inbox.iter().chain(path).cloned().collect();
    Ok(all
        .iter()
        .find(|stored| stored.mailbox.path == path)
        .or_else(|| {
            all.iter()
                .find(|stored| !inbox.is_empty() && stored.mailbox.path == below_inbox)
        })
        .map(|stored| stored.mailbox.id))
}

/// A message file of a Maildir.
struct MaildirFile {
    path: String,
    name: String,
    directory: &'static str,
}
