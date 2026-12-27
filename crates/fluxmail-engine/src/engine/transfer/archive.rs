//! Importing a Maildir. The engine reads it through the host's
//! [`Files`](crate::Files), a message at a time, into chunks stored as
//! [`import_messages`](Engine::import_messages) stores them.

#[cfg(test)]
mod tests;

use fluxmail_proto::{AccountId, MailboxId, MailboxRole};

use super::maildir::{self, CUR, NEW};
use super::{MAX_IMPORT_MESSAGE, Tally, import_target, mbox};
use crate::engine::Engine;
use crate::engine::place::role_mailbox;
use crate::{Error, FileError, FileErrorKind, Storage};

impl Engine {
    /// Stores the messages of the Maildir at `path` in `mailbox`.
    pub(in crate::engine) fn import_maildir(
        &self,
        mailbox: MailboxId,
        path: &str,
    ) -> Result<(), Error> {
        let account = import_target(&*self.shared.lock()?, mailbox)?.0;
        let mut tally = Tally::default();
        let done = self.store_maildir(mailbox, path, &mut tally);
        self.conclude_import(account, Some(mailbox), tally, done)
    }

    fn store_maildir(
        &self,
        mailbox: MailboxId,
        path: &str,
        tally: &mut Tally,
    ) -> Result<(), Error> {
        let (account, placement) = import_target(&*self.shared.lock()?, mailbox)?;
        let found = self.maildir_files(path)?.ok_or_else(|| {
            Error::InvalidTransfer(
                "the directory is not a Maildir: it has no cur or new".to_owned(),
            )
        })?;
        if found.is_empty() {
            return Err(Error::InvalidTransfer(
                "the Maildir holds no message".to_owned(),
            ));
        }
        let files = &*self.shared.files;
        let messages = found.into_iter().map(|found| {
            let raw = files.read(&found.path)?;
            Ok(mbox::Imported {
                // Mail programs keep a Maildir's lines in LF.
                raw: mbox::with_crlf(raw),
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
        let mut tally = Tally::default();
        let done = self.store_maildir_tree(account, path, &mut tally);
        self.conclude_import(account, None, tally, done)
    }

    fn store_maildir_tree(
        &self,
        account: AccountId,
        path: &str,
        tally: &mut Tally,
    ) -> Result<(), Error> {
        let files = &*self.shared.files;
        let mut folders: Vec<(Vec<String>, String)> = files
            .list(path)?
            .into_iter()
            .filter(|entry| entry.is_dir)
            .filter_map(|entry| {
                maildir::folder_of_dir(&entry.name).map(|folder| (folder, entry.name))
            })
            .collect();
        folders.sort();
        let root_has_mail = self
            .maildir_files(path)?
            .is_some_and(|found| !found.is_empty());
        if root_has_mail {
            let inbox = role_mailbox(&*self.shared.lock()?, account, MailboxRole::Inbox)?;
            self.store_maildir(inbox, path, tally)?;
        }
        for (folder, name) in folders {
            let dir = files.join(path, &name);
            if self
                .maildir_files(&dir)?
                .is_none_or(|found| found.is_empty())
            {
                continue;
            }
            let mailbox = self.ensure_folder(account, &folder)?;
            self.store_maildir(mailbox, &dir, tally)?;
        }
        Ok(())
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
