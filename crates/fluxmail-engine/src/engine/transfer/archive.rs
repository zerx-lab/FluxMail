//! Exporting a folder or an account to files, and importing a Maildir.
//!
//! The engine writes through the host's [`Files`](crate::Files), one message
//! at a time: a message is read (unless exporting local originals only,
//! missing originals are fetched as [`Query::MessageSource`](fluxmail_proto::Query) does),
//! framed, and written, so that a folder larger than memory exports. An mbox
//! file is written in pieces of about [`EXPORT_CHUNK`] bytes, a Maildir
//! message in one piece into `tmp` and then moved to `cur` or `new`, as
//! mail programs do, so a reader never sees half a message.
//!
//! The same host reads a Maildir back, a message at a time, into chunks
//! stored as [`import_messages`](Engine::import_messages) stores them.

#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, HashSet};

use fluxmail_proto::{
    AccountId, ArchiveFilter, ArchiveFormat, ArchiveScope, ArchiveSource, ExportReport,
    MAX_ARCHIVE_SELECTION, MailboxId, MailboxRole, MessageId, MessageSummary, Pop3MaildirInbox,
    SearchCriteria, SearchScope, ServerSettings,
};

use super::maildir::{self, CUR, FOLDER_MARKER, NEW, TMP};
use super::{MAX_IMPORT_MESSAGE, Tally, import_target, mbox};
use crate::driver::Placement;
use crate::engine::Engine;
use crate::engine::folders::folder_name;
use crate::engine::place::{account_settings, announce_mailboxes, role_mailbox};
use crate::{Error, FileError, FileErrorKind, Storage, StoredMailbox};

/// How many messages of a folder are looked up at a time while it is
/// exported.
const EXPORT_PAGE: usize = 100;

/// How many messages one page holds while the ids of a folder are listed.
const LISTING_PAGE: u32 = 1000;

/// How many bytes of an mbox file are gathered before they are written.
pub(super) const EXPORT_CHUNK: usize = 1024 * 1024;

/// A snapshot of ids, never of the bodies. A selection can span folders.
struct ArchiveMessages {
    ids: Vec<MessageId>,
    mailbox: Option<MailboxId>,
    source: ArchiveSource,
}

impl Engine {
    /// Writes the messages of one folder to `path`: an mbox file, or a
    /// Maildir directory.
    pub(in crate::engine) fn export_mailbox(
        &self,
        mailbox: MailboxId,
        format: ArchiveFormat,
        path: &str,
    ) -> Result<ExportReport, Error> {
        self.export_archive(
            ArchiveScope::Mailbox {
                mailbox,
                filter: ArchiveFilter::All,
            },
            format,
            ArchiveSource::FetchMissing,
            path,
        )
    }

    pub(in crate::engine) fn export_archive(
        &self,
        scope: ArchiveScope,
        format: ArchiveFormat,
        source: ArchiveSource,
        path: &str,
    ) -> Result<ExportReport, Error> {
        let mut report = ExportReport::default();
        let messages = match scope {
            ArchiveScope::Account(account) => {
                return self.export_account_from(account, format, source, path);
            }
            ArchiveScope::Mailbox { mailbox, filter } => {
                let storage = self.shared.lock()?;
                let stored = storage
                    .mailbox(mailbox)?
                    .ok_or(Error::MailboxNotFound(mailbox))?;
                if !stored.mailbox.selectable {
                    return Err(Error::MailboxUnusable(mailbox));
                }
                Self::message_ids(&*storage, mailbox, filter, source)?
            }
            ArchiveScope::Messages(mut ids) => {
                if format != ArchiveFormat::Mbox
                    || !(1..=MAX_ARCHIVE_SELECTION).contains(&ids.len())
                {
                    return Err(Error::InvalidTransfer(
                        "expected a nonempty, bounded mbox selection".to_owned(),
                    ));
                }
                let mut seen = HashSet::new();
                ids.retain(|id| seen.insert(*id));
                ArchiveMessages {
                    ids,
                    mailbox: None,
                    source,
                }
            }
        };
        match format {
            ArchiveFormat::Mbox => self.export_mbox(&messages, path, &mut report)?,
            ArchiveFormat::Maildir => self.export_maildir(&messages, path, true, &mut report)?,
        }
        Ok(report)
    }

    /// Writes every selectable folder of the account below `path`: with
    /// `Mbox` one file per folder, with `Maildir` a Maildir++ tree.
    pub(in crate::engine) fn export_account(
        &self,
        account: AccountId,
        format: ArchiveFormat,
        path: &str,
    ) -> Result<ExportReport, Error> {
        self.export_account_from(account, format, ArchiveSource::FetchMissing, path)
    }

    fn export_account_from(
        &self,
        account: AccountId,
        format: ArchiveFormat,
        source: ArchiveSource,
        path: &str,
    ) -> Result<ExportReport, Error> {
        // Take the membership of every folder together. Listing the next
        // folder after writing the first could count a move twice or omit
        // it entirely without reporting a skipped message. The lock is
        // released before any file or network access.
        let folders: Vec<(StoredMailbox, ArchiveMessages)> = {
            let storage = self.shared.lock()?;
            storage
                .account(account)?
                .ok_or(Error::AccountNotFound(account))?;
            storage
                .mailboxes(Some(account))?
                .into_iter()
                .filter(|stored| stored.mailbox.selectable)
                .map(|stored| {
                    let messages = Self::message_ids(
                        &*storage,
                        stored.mailbox.id,
                        ArchiveFilter::All,
                        source,
                    )?;
                    Ok((stored, messages))
                })
                .collect::<Result<_, Error>>()?
        };
        let files = &*self.shared.files;
        files.create_dir_all(path)?;
        let mut report = ExportReport::default();
        match format {
            ArchiveFormat::Mbox => {
                for (stored, messages) in &folders {
                    let file = files.join(path, &maildir::mbox_file(&stored.mailbox.path));
                    self.export_mbox(messages, &file, &mut report)?;
                }
            }
            ArchiveFormat::Maildir => {
                let inbox = folders
                    .iter()
                    .map(|(stored, _)| stored)
                    .find(|stored| stored.mailbox.role == MailboxRole::Inbox);
                // The root is a Maildir even when the account has no inbox.
                for part in [CUR, NEW, TMP] {
                    files.create_dir_all(&files.join(path, part))?;
                }
                let paths: HashSet<&[String]> = folders
                    .iter()
                    .map(|(stored, _)| stored.mailbox.path.as_slice())
                    .collect();
                for (stored, messages) in &folders {
                    if inbox.is_some_and(|inbox| inbox.mailbox.id == stored.mailbox.id) {
                        self.export_maildir(messages, path, false, &mut report)?;
                        continue;
                    }
                    // A folder below the inbox is named without it, unless
                    // that is the path of another folder: every folder has a
                    // directory of its own.
                    let relative = inbox
                        .map(|inbox| inbox.mailbox.path.as_slice())
                        .and_then(|prefix| stored.mailbox.path.strip_prefix(prefix))
                        .filter(|rest| !rest.is_empty() && !paths.contains(rest))
                        .unwrap_or(&stored.mailbox.path);
                    let dir = files.join(path, &maildir::folder_dir(relative));
                    self.export_maildir(messages, &dir, true, &mut report)?;
                    files.create(&files.join(&dir, FOLDER_MARKER))?.finish()?;
                }
            }
        }
        Ok(report)
    }

    /// Hands `visit` every message in order, one page of summaries at a time.
    /// A message deleted or moved out of its folder
    /// meanwhile is counted as skipped, and one whose text cannot be had now
    /// (its server refuses it, or a move has yet to place it) as unreadable.
    fn each_message(
        &self,
        messages: &ArchiveMessages,
        report: &mut ExportReport,
        mut visit: impl FnMut(&MessageSummary, &[u8]) -> Result<(), Error>,
    ) -> Result<(), Error> {
        for ids in messages.ids.chunks(EXPORT_PAGE) {
            let page = self.shared.lock()?.summaries(ids)?;
            let gone = ids.len().saturating_sub(page.len());
            report.skipped = report
                .skipped
                .saturating_add(u32::try_from(gone).unwrap_or(u32::MAX));
            for summary in &page {
                if messages
                    .mailbox
                    .is_some_and(|mailbox| mailbox != summary.mailbox)
                {
                    report.skipped = report.skipped.saturating_add(1);
                    continue;
                }
                let raw = match messages.source {
                    ArchiveSource::FetchMissing => {
                        self.message_source(summary.id).map(|s| Some(s.raw.0))
                    }
                    ArchiveSource::LocalOnly => {
                        let storage = self.shared.lock()?;
                        match storage.message_body(summary.id)? {
                            None if storage.message_location(summary.id)?.is_none() => {
                                Err(Error::MessageNotFound(summary.id))
                            }
                            held => Ok(held),
                        }
                    }
                };
                match raw {
                    Ok(Some(raw)) => {
                        visit(summary, &raw)?;
                        report.messages = report.messages.saturating_add(1);
                        report.bytes = report
                            .bytes
                            .saturating_add(u64::try_from(raw.len()).unwrap_or(u64::MAX));
                    }
                    Ok(None) => {
                        report.unreadable = report.unreadable.saturating_add(1);
                    }
                    Err(Error::MessageNotFound(_) | Error::MessageGone(_)) => {
                        report.skipped = report.skipped.saturating_add(1);
                    }
                    Err(error) if is_unreadable(&error) => {
                        log::warn!("message {} is left out of an export: {error}", summary.id);
                        report.unreadable = report.unreadable.saturating_add(1);
                    }
                    Err(error) => return Err(error),
                }
            }
        }
        Ok(())
    }

    /// The ids of the folder's messages, newest first, those its list hides
    /// (snoozed, set aside, held or blocked senders) included. They are
    /// listed under one lock, so nothing changes between two pages.
    fn message_ids(
        storage: &dyn Storage,
        mailbox: MailboxId,
        filter: ArchiveFilter,
        source: ArchiveSource,
    ) -> Result<ArchiveMessages, Error> {
        let criteria = SearchCriteria {
            unread: (filter == ArchiveFilter::Unread).then_some(true),
            flagged: (filter == ArchiveFilter::Starred).then_some(true),
            ..SearchCriteria::default()
        };
        let mut ids = Vec::new();
        let mut after = None;
        loop {
            let page = storage.search(
                SearchScope::Mailbox(mailbox),
                &criteria,
                after,
                LISTING_PAGE,
            )?;
            let Some(last) = page.last() else {
                return Ok(ArchiveMessages {
                    ids,
                    mailbox: Some(mailbox),
                    source,
                });
            };
            after = Some((last.date, last.id));
            ids.extend(page.iter().map(|summary| summary.id));
        }
    }

    /// One mbox file at `path`. Dropped half written, the file goes.
    fn export_mbox(
        &self,
        messages: &ArchiveMessages,
        path: &str,
        report: &mut ExportReport,
    ) -> Result<(), Error> {
        let mut writer = self.shared.files.create(path)?;
        let mut buffer = Vec::new();
        self.each_message(messages, report, |summary, raw| {
            let sender = summary.from.as_ref().map(|from| from.address.as_str());
            mbox::write(&mut buffer, sender, summary.date, summary.flags, raw);
            if buffer.len() >= EXPORT_CHUNK {
                writer.write_all(&buffer)?;
                buffer.clear();
            }
            Ok(())
        })?;
        if !buffer.is_empty() {
            writer.write_all(&buffer)?;
        }
        writer.finish()?;
        report.folders = report.folders.saturating_add(1);
        Ok(())
    }

    /// The folder as the Maildir `path`; `make_dirs` when its `cur`, `new`
    /// and `tmp` are not made yet.
    fn export_maildir(
        &self,
        messages: &ArchiveMessages,
        path: &str,
        make_dirs: bool,
        report: &mut ExportReport,
    ) -> Result<(), Error> {
        let files = &*self.shared.files;
        if make_dirs {
            files.create_dir_all(path)?;
            for part in [CUR, NEW, TMP] {
                files.create_dir_all(&files.join(path, part))?;
            }
        }
        let tmp = files.join(path, TMP);
        self.each_message(messages, report, |summary, raw| {
            let (directory, name) = maildir::file_name(summary.date, summary.id, summary.flags);
            let staged = files.join(&tmp, &name);
            let mut writer = files.create(&staged)?;
            writer.write_all(raw)?;
            writer.finish()?;
            files.rename(&staged, &files.join(&files.join(path, directory), &name))?;
            Ok(())
        })?;
        report.folders = report.folders.saturating_add(1);
        Ok(())
    }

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

/// Whether `error`, which asking for one message gave, says nothing of the
/// others: they can still be exported.
fn is_unreadable(error: &Error) -> bool {
    match error {
        Error::MessageBusy(_) | Error::MessageMoved(_) => true,
        Error::Remote(remote) => remote.is_refusal(),
        _ => false,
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
