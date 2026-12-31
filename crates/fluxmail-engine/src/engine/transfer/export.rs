//! Exporting an account, a folder or single messages to files.
//!
//! The engine writes through the host's [`Files`](crate::Files), one message
//! at a time: a message is read (unless only local originals are wanted, one
//! whose text is not stored is fetched from its server first, as
//! [`Query::MessageSource`](fluxmail_proto::Query) does),
//! framed, and written, so that a folder larger than memory exports. An mbox
//! file is written in pieces of about [`EXPORT_CHUNK`] bytes, a Maildir
//! message in one piece into `tmp` and then moved to `cur` or `new`, as
//! mail programs do, so a reader never sees half a message.
//!
//! Messages that are only on the server go from there into the files without
//! being stored: an export of years of mail must not leave a copy of it here.
//! The server lists the ids first; those stored here are taken out under the
//! same lock that lists the stored messages, so mail that is synced meanwhile
//! is neither missed nor written twice.

#[cfg(test)]
mod tests;

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::time::Duration;

use fluxmail_proto::{
    AccountId, ArchiveFilter, ArchiveFormat, ArchiveScope, ArchiveSource, Correspondent, Event,
    ExportFilter, ExportProgress, ExportReport, ExportRequest, ExportSource, MAX_ARCHIVE_SELECTION,
    MailboxId, MailboxRole, MessageFlags, MessageId, MessageSummary, SearchCriteria, SearchScope,
};

use super::maildir::{self, CUR, FOLDER_MARKER, NEW, TMP};
use super::{add, mbox};
use crate::driver::{self, Head, RemoteHead, Reply, Request};
use crate::engine::Engine;
use crate::engine::read::Stored;
use crate::shared::STOP_CHECK;
use crate::{Abandon, Error, RemoteErrorKind, Storage, StoredMailbox, Uid, ops, parse, retry};

/// How many stored messages are looked up at a time.
const PAGE: usize = 100;

/// How many messages one page holds while the ids of a folder are listed.
const LISTING_PAGE: u32 = 1000;

/// How many messages a server describes in one request.
const HEADS: usize = 50;

/// How many bytes of an mbox file are gathered before they are written.
pub(super) const EXPORT_CHUNK: usize = 1024 * 1024;

/// A server judges a message by when it received it, the export by its own
/// date. The server is asked for this many seconds more on either side, and
/// the exact dates are compared here.
const DATE_SLACK: i64 = 2 * 24 * 60 * 60;

/// The seconds before each new attempt at a server that is lost or holds
/// requests back. An export can take hours: a short outage must not throw it
/// away.
#[cfg(not(test))]
const PAUSES: [u64; 5] = [2, 5, 15, 30, 60];
#[cfg(test)]
const PAUSES: [u64; 5] = [0; 5];

/// How long an export waits before a new attempt: the `planned` seconds, and
/// as long as the server `asked` when that is more.
fn wait_before_retry(planned: u64, asked: Option<Duration>) -> Duration {
    Duration::from_secs(planned).max(asked.map_or(Duration::ZERO, retry::honored))
}

impl Engine {
    /// Writes the messages `request` asks for. Gives up once `abandon` is
    /// set, by the caller or by [`stop_export`](Self::stop_export).
    pub(in crate::engine) fn export_mail(
        &self,
        request: &ExportRequest,
        abandon: &Abandon,
    ) -> Result<ExportReport, Error> {
        let running = Running::start(self, &request.path, abandon)?;
        let mut filter = request.filter.clone();
        filter.from = filter
            .from
            .map(|from| from.trim().to_lowercase())
            .filter(|from| !from.is_empty());
        let mut export = Export {
            running,
            format: request.format,
            path: &request.path,
            server: request.server,
            originals: ArchiveSource::FetchMissing,
            filter,
            report: ExportReport::default(),
        };
        match &request.source {
            ExportSource::Account(account) => export.account(*account)?,
            ExportSource::Mailbox(mailbox) => export.mailbox(*mailbox)?,
            ExportSource::Messages(messages) => {
                if messages.is_empty() {
                    return Err(Error::InvalidTransfer("no message to export".to_owned()));
                }
                export.picked(messages)?;
            }
        }
        Ok(export.report)
    }

    /// Writes the messages of one folder to `path`: an mbox file, or a
    /// Maildir directory.
    pub(in crate::engine) fn export_mailbox(
        &self,
        mailbox: MailboxId,
        format: ArchiveFormat,
        path: &str,
        abandon: &Abandon,
    ) -> Result<ExportReport, Error> {
        self.export_archive(
            ArchiveScope::Mailbox {
                mailbox,
                filter: ArchiveFilter::All,
            },
            format,
            ArchiveSource::FetchMissing,
            path,
            abandon,
        )
    }

    /// Writes every selectable folder of the account below `path`: with
    /// `Mbox` one file per folder, with `Maildir` a Maildir++ tree.
    pub(in crate::engine) fn export_account(
        &self,
        account: AccountId,
        format: ArchiveFormat,
        path: &str,
        abandon: &Abandon,
    ) -> Result<ExportReport, Error> {
        self.export_archive(
            ArchiveScope::Account(account),
            format,
            ArchiveSource::FetchMissing,
            path,
            abandon,
        )
    }

    /// Writes what `scope` names of the mail stored here, its missing
    /// originals fetched or left out as `source` says.
    pub(in crate::engine) fn export_archive(
        &self,
        scope: ArchiveScope,
        format: ArchiveFormat,
        source: ArchiveSource,
        path: &str,
        abandon: &Abandon,
    ) -> Result<ExportReport, Error> {
        let mut export = Export {
            running: Running::start(self, path, abandon)?,
            format,
            path,
            server: false,
            originals: source,
            filter: ExportFilter::default(),
            report: ExportReport::default(),
        };
        match scope {
            ArchiveScope::Account(account) => export.account(account)?,
            ArchiveScope::Mailbox { mailbox, filter } => {
                export.filter.unread = (filter == ArchiveFilter::Unread).then_some(true);
                export.filter.flagged = (filter == ArchiveFilter::Starred).then_some(true);
                export.mailbox(mailbox)?;
            }
            ArchiveScope::Messages(ids) => {
                if format != ArchiveFormat::Mbox
                    || !(1..=MAX_ARCHIVE_SELECTION).contains(&ids.len())
                {
                    return Err(Error::InvalidTransfer(
                        "expected a nonempty, bounded mbox selection".to_owned(),
                    ));
                }
                export.picked(&ids)?;
                // The one file counts as a folder here.
                export.report.folders = 1;
            }
        }
        Ok(export.report)
    }

    /// Ends the running export to `path`, if there is one.
    pub(in crate::engine) fn stop_export(&self, path: &str) {
        self.shared.stop_export(path);
    }
}

/// An export that can be stopped by its path, for as long as this lives.
struct Running<'a> {
    engine: &'a Engine,
    path: &'a str,
    abandon: &'a Abandon,
    done: u32,
    total: u32,
    /// The second of the last progress announced.
    announced: Option<i64>,
    /// Whether a server answered a request of this export.
    reached: Cell<bool>,
}

impl<'a> Running<'a> {
    fn start(engine: &'a Engine, path: &'a str, abandon: &'a Abandon) -> Result<Self, Error> {
        if abandon.is_abandoned() {
            return Err(Error::ExportStopped);
        }
        if engine.shared.begin_export(path, abandon) {
            Ok(Self {
                engine,
                path,
                abandon,
                done: 0,
                total: 0,
                announced: None,
                reached: Cell::new(false),
            })
        } else {
            Err(Error::InvalidTransfer(
                "another export writes to this path".to_owned(),
            ))
        }
    }
}

impl Drop for Running<'_> {
    fn drop(&mut self) {
        self.engine.shared.end_export(self.path);
    }
}

/// The messages that go into one file or directory.
struct Selection {
    held: Vec<MessageId>,
    /// The folder `held` was listed in: a message that has left it since is
    /// not written. `None` for messages picked one by one.
    mailbox: Option<MailboxId>,
    /// Whether the filter has yet to be applied to `held`.
    unfiltered: bool,
    server: Option<ServerMail>,
}

/// Messages of a folder that are only on its server.
struct ServerMail {
    account: AccountId,
    mailbox: MailboxId,
    /// As [`Request::List`] names them.
    ids: Vec<String>,
}

impl Selection {
    fn len(&self) -> usize {
        let server = self.server.as_ref().map_or(0, |server| server.ids.len());
        self.held.len().saturating_add(server)
    }
}

/// What the formats write of a message besides its text.
struct Entry {
    /// Unlike that of any other message in the same directory.
    name: String,
    sender: Option<String>,
    date: i64,
    flags: MessageFlags,
}

type Visit<'a> = dyn FnMut(&Entry, &[u8]) -> Result<(), Error> + 'a;

struct Export<'a> {
    running: Running<'a>,
    format: ArchiveFormat,
    path: &'a str,
    /// Whether mail that is only on the server goes into the export.
    server: bool,
    /// Whether a stored message without its original is fetched or left out.
    originals: ArchiveSource,
    /// With `from` in lowercase and absent when empty.
    filter: ExportFilter,
    report: ExportReport,
}

impl Export<'_> {
    /// One folder, as an mbox file or a Maildir.
    fn mailbox(&mut self, mailbox: MailboxId) -> Result<(), Error> {
        let engine = self.running.engine;
        let stored = engine
            .shared
            .lock()?
            .mailbox(mailbox)?
            .ok_or(Error::MailboxNotFound(mailbox))?;
        if !stored.mailbox.selectable {
            return Err(Error::MailboxUnusable(mailbox));
        }
        let listed = self.on_server(&stored)?;
        let selection = {
            let storage = engine.shared.lock()?;
            // Read again: a first sync may have numbered it meanwhile.
            let stored = storage
                .mailbox(mailbox)?
                .ok_or(Error::MailboxNotFound(mailbox))?;
            self.select(&*storage, &stored, listed)?
        };
        self.running.count(selection.len())?;
        self.write(&selection, self.path, true)?;
        self.report.folders = 1;
        Ok(())
    }

    /// The picked messages, each once, in the order they were picked.
    fn picked(&mut self, messages: &[MessageId]) -> Result<(), Error> {
        let mut seen = HashSet::new();
        let selection = Selection {
            held: messages
                .iter()
                .copied()
                .filter(|id| seen.insert(*id))
                .collect(),
            mailbox: None,
            unfiltered: true,
            server: None,
        };
        self.running.count(selection.len())?;
        self.write(&selection, self.path, true)
    }

    /// Every selectable folder: with `Mbox` one file per folder, with
    /// `Maildir` a Maildir++ tree. A folder the filter leaves empty is not
    /// written.
    fn account(&mut self, account: AccountId) -> Result<(), Error> {
        let path = self.path;
        let engine = self.running.engine;
        // The server is listed first: no lock is held meanwhile.
        let mut listed = HashMap::new();
        if self.server {
            let folders = selectable_folders(&*engine.shared.lock()?, account)?;
            for stored in &folders {
                listed.insert(stored.mailbox.id, self.on_server(stored)?);
            }
        }
        // Take the membership of every folder together. Listing the next
        // folder after writing the first could count a move twice or omit
        // it entirely without reporting a skipped message. The lock is
        // released before any file is written.
        let (folders, selections) = {
            let storage = engine.shared.lock()?;
            let folders = selectable_folders(&*storage, account)?;
            let selections = folders
                .iter()
                .map(|stored| {
                    let listed = listed.remove(&stored.mailbox.id).unwrap_or_default();
                    self.select(&*storage, stored, listed)
                })
                .collect::<Result<Vec<_>, Error>>()?;
            (folders, selections)
        };
        let filtered = self.filter != ExportFilter::default();
        // Named among all the folders, so that a folder is called the same
        // whatever the filter leaves out.
        let chosen: Vec<_> = folder_names(self.format, &folders)
            .into_iter()
            .zip(selections)
            .filter(|(_, selection)| !(filtered && selection.len() == 0))
            .collect();
        self.running.count(
            chosen
                .iter()
                .fold(0, |total, (_, chosen)| total.saturating_add(chosen.len())),
        )?;

        let files = &*engine.shared.files;
        files.create_dir_all(path)?;
        match self.format {
            ArchiveFormat::Mbox => {
                for (name, selection) in &chosen {
                    self.running.check()?;
                    let file = files.join(path, &format!("{name}.mbox"));
                    self.write(selection, &file, true)?;
                    add(&mut self.report.folders, 1);
                }
            }
            ArchiveFormat::Maildir => {
                // The root is a Maildir even when the account has no inbox.
                for part in [CUR, NEW, TMP] {
                    files.create_dir_all(&files.join(path, part))?;
                }
                for (name, selection) in &chosen {
                    self.running.check()?;
                    add(&mut self.report.folders, 1);
                    if name.is_empty() {
                        self.write(selection, path, false)?;
                        continue;
                    }
                    let dir = files.join(path, name);
                    self.write(selection, &dir, true)?;
                    files.create(&files.join(&dir, FOLDER_MARKER))?.finish()?;
                }
            }
        }
        Ok(())
    }

    /// What the folder's server lists of it, when mail that is only there
    /// goes into the export.
    fn on_server(&mut self, stored: &StoredMailbox) -> Result<Vec<String>, Error> {
        self.running.check()?;
        if !self.server || stored.local || ops::is_placeholder(&stored.remote) {
            return Ok(Vec::new());
        }
        self.listed(stored.mailbox.account, stored.mailbox.id)
    }

    /// The messages of the folder the export takes, newest first, those its
    /// list hides (snoozed, set aside, held or blocked senders) included.
    /// Of `ids`, which its server lists, those not stored here.
    fn select(
        &self,
        storage: &dyn Storage,
        stored: &StoredMailbox,
        mut ids: Vec<String>,
    ) -> Result<Selection, Error> {
        self.running.check()?;
        let mailbox = stored.mailbox.id;
        let criteria = SearchCriteria {
            since: self.filter.since,
            before: self.filter.before,
            unread: self.filter.unread,
            flagged: self.filter.flagged,
            from: self.filter.from.clone(),
            ..SearchCriteria::default()
        };
        let held = message_ids(storage, mailbox, &criteria)?;
        if !ids.is_empty() {
            let known: HashSet<String> = storage
                .refs_in(mailbox, 1..=Uid::MAX)?
                .iter()
                .filter_map(|message| driver::listed_id(stored, message))
                .collect();
            ids.retain(|id| !known.contains(id));
        }
        Ok(Selection {
            held,
            mailbox: Some(mailbox),
            unfiltered: false,
            server: (!ids.is_empty()).then_some(ServerMail {
                account: stored.mailbox.account,
                mailbox,
                ids,
            }),
        })
    }

    /// The ids of what the folder's server holds, stored here or not. A
    /// server that refuses to list the folder is counted, and the export goes
    /// on with what is here.
    fn listed(&mut self, account: AccountId, mailbox: MailboxId) -> Result<Vec<String>, Error> {
        let row = self.running.engine.shared.lock()?.account(account)?;
        let Some(settings) = row.and_then(|row| row.settings) else {
            return Ok(Vec::new());
        };
        let criteria = driver::listing_criteria(
            &settings,
            SearchCriteria {
                since: self
                    .filter
                    .since
                    .map(|since| since.saturating_sub(DATE_SLACK)),
                before: self
                    .filter
                    .before
                    .map(|before| before.saturating_add(DATE_SLACK)),
                unread: self.filter.unread,
                flagged: self.filter.flagged,
                has_attachments: self.filter.has_attachments,
                from: self.filter.from.clone(),
                ..SearchCriteria::default()
            },
        );
        let mut ids = Vec::new();
        if driver::stores_what_it_lists(&settings) {
            let stored = self.running.patiently(|running| {
                running.ask(
                    account,
                    Request::Search {
                        approval: None,
                        mailboxes: vec![mailbox],
                        criteria: criteria.clone(),
                        limit: 1,
                    },
                )
            });
            return match stored {
                Ok(_) => Ok(ids),
                Err(error) => self.unlisted(mailbox, error).map(|()| ids),
            };
        }
        let mut page = None;
        loop {
            let listed = self
                .running
                .patiently(|running| {
                    running.ask(
                        account,
                        Request::List {
                            mailbox,
                            criteria: criteria.clone(),
                            page: page.clone(),
                        },
                    )
                })
                .and_then(Reply::listed);
            match listed {
                Ok((found, next)) => {
                    ids.extend(found);
                    if next.is_none() {
                        return Ok(ids);
                    }
                    page = next;
                }
                Err(error) => return self.unlisted(mailbox, error).map(|()| ids),
            }
        }
    }

    /// Counts a folder whose server refused to list it; any other error ends
    /// the export.
    fn unlisted(&mut self, mailbox: MailboxId, error: Error) -> Result<(), Error> {
        if !is_unreadable(&error) {
            return Err(error);
        }
        log::warn!("the server did not list mailbox {mailbox} for an export: {error}");
        add(&mut self.report.unlisted, 1);
        Ok(())
    }

    fn write(&mut self, selection: &Selection, path: &str, make_dirs: bool) -> Result<(), Error> {
        match self.format {
            ArchiveFormat::Mbox => self.mbox(selection, path),
            ArchiveFormat::Maildir => self.maildir(selection, path, make_dirs),
        }
    }

    /// One mbox file at `path`. Dropped half written, the file goes.
    fn mbox(&mut self, selection: &Selection, path: &str) -> Result<(), Error> {
        let mut writer = self.running.engine.shared.files.create(path)?;
        let mut buffer = Vec::new();
        self.each(selection, &mut |entry, raw| {
            let sender = entry.sender.as_deref();
            mbox::write(&mut buffer, sender, entry.date, entry.flags, raw);
            if buffer.len() >= EXPORT_CHUNK {
                writer.write_all(&buffer)?;
                buffer.clear();
            }
            Ok(())
        })?;
        if !buffer.is_empty() {
            writer.write_all(&buffer)?;
        }
        self.running.check()?;
        writer.finish()?;
        Ok(())
    }

    /// The Maildir `path`; `make_dirs` when its `cur`, `new` and `tmp` are
    /// not made yet.
    fn maildir(&mut self, selection: &Selection, path: &str, make_dirs: bool) -> Result<(), Error> {
        let files = &*self.running.engine.shared.files;
        if make_dirs {
            files.create_dir_all(path)?;
            for part in [CUR, NEW, TMP] {
                files.create_dir_all(&files.join(path, part))?;
            }
        }
        let tmp = files.join(path, TMP);
        self.each(selection, &mut |entry, raw| {
            let (directory, name) = maildir::file_name(entry.date, &entry.name, entry.flags);
            let staged = files.join(&tmp, &name);
            let mut writer = files.create(&staged)?;
            writer.write_all(raw)?;
            writer.finish()?;
            files.rename(&staged, &files.join(&files.join(path, directory), &name))?;
            Ok(())
        })
    }

    /// Hands `visit` every message of the selection with its text, a page at
    /// a time. A message deleted or moved out of its folder meanwhile is
    /// counted as skipped, and one whose text cannot be had now (it is not
    /// here and not to be fetched, its server refuses it, or a move has yet
    /// to place it) as unreadable.
    fn each(&mut self, selection: &Selection, visit: &mut Visit<'_>) -> Result<(), Error> {
        for ids in selection.held.chunks(PAGE) {
            let page = self.running.engine.shared.lock()?.summaries(ids)?;
            let gone = ids.len().saturating_sub(page.len());
            add(&mut self.report.skipped, gone);
            self.running.advance(gone)?;
            for summary in &page {
                self.running.check()?;
                if selection
                    .mailbox
                    .is_some_and(|mailbox| mailbox != summary.mailbox)
                {
                    add(&mut self.report.skipped, 1);
                } else {
                    self.held(summary, selection.unfiltered, visit)?;
                }
                self.running.advance(1)?;
            }
        }
        let Some(server) = &selection.server else {
            return Ok(());
        };
        for ids in server.ids.chunks(HEADS) {
            let heads = self.heads(server, ids)?;
            for (id, head) in ids.iter().zip(heads) {
                self.running.check()?;
                match head {
                    Head::Found(head) => self.remote(server, id, &head, visit)?,
                    Head::Gone => add(&mut self.report.skipped, 1),
                    Head::Unreadable => add(&mut self.report.unreadable, 1),
                }
                self.running.advance(1)?;
            }
        }
        Ok(())
    }

    fn held(
        &mut self,
        summary: &MessageSummary,
        unfiltered: bool,
        visit: &mut Visit<'_>,
    ) -> Result<(), Error> {
        let files = summary.has_attachments;
        let left_out =
            unfiltered && !self.takes(summary.date, summary.from.as_ref(), summary.flags);
        if left_out || !self.takes_files(files) {
            return Ok(());
        }
        let raw = match self.original(summary.id) {
            Ok(Some(raw)) => raw,
            Ok(None) => {
                add(&mut self.report.unreadable, 1);
                return Ok(());
            }
            Err(error) => return self.left_out(error),
        };
        self.running.check()?;
        let entry = Entry {
            name: format!("M{}", summary.id.get()),
            sender: sender(summary.from.as_ref()),
            date: summary.date,
            flags: summary.flags,
        };
        self.finish(&entry, &raw, files, visit)?;
        Ok(())
    }

    /// The original of a stored message; `None` when it is not here and the
    /// export fetches none.
    fn original(&self, id: MessageId) -> Result<Option<Vec<u8>>, Error> {
        match self.originals {
            ArchiveSource::FetchMissing => self
                .running
                .patiently(|running| running.source(id))
                .map(Some),
            ArchiveSource::LocalOnly => {
                let storage = self.running.engine.shared.lock()?;
                match storage.message_body(id)? {
                    None if storage.message_location(id)?.is_none() => {
                        Err(Error::MessageNotFound(id))
                    }
                    held => Ok(held),
                }
            }
        }
    }

    fn remote(
        &mut self,
        server: &ServerMail,
        id: &str,
        head: &RemoteHead,
        visit: &mut Visit<'_>,
    ) -> Result<(), Error> {
        if !self.takes(head.date, head.from.as_ref(), head.flags)
            || !self.takes_files(head.has_attachments)
        {
            return Ok(());
        }
        let raw = self
            .running
            .patiently(|running| {
                running.ask(
                    server.account,
                    Request::Raw {
                        mailbox: server.mailbox,
                        id: id.to_owned(),
                    },
                )
            })
            .and_then(Reply::raw);
        let raw = match raw {
            Ok(Some(raw)) => raw,
            Ok(None) => {
                add(&mut self.report.skipped, 1);
                return Ok(());
            }
            Err(error) => return self.left_out(error),
        };
        let entry = Entry {
            name: format!("S{}", self.report.from_server.saturating_add(1)),
            sender: sender(head.from.as_ref()),
            date: head.date,
            flags: head.flags,
        };
        if self.finish(&entry, &raw, head.has_attachments, visit)? {
            add(&mut self.report.from_server, 1);
        }
        Ok(())
    }

    /// Counts a message whose text could not be had; an error that would
    /// meet the others as well ends the export.
    fn left_out(&mut self, error: Error) -> Result<(), Error> {
        match error {
            Error::MessageNotFound(_) | Error::MessageGone(_) => {
                add(&mut self.report.skipped, 1);
            }
            error if is_unreadable(&error) => {
                log::warn!("a message is left out of an export: {error}");
                add(&mut self.report.unreadable, 1);
            }
            error => return Err(error),
        }
        Ok(())
    }

    /// Writes a message, unless its text shows now that the filter leaves it
    /// out. Returns whether it was written.
    fn finish(
        &mut self,
        entry: &Entry,
        raw: &[u8],
        files: Option<bool>,
        visit: &mut Visit<'_>,
    ) -> Result<bool, Error> {
        if files.is_none() && self.filter.has_attachments.is_some() {
            let body = parse::body(MessageId::new(0), raw);
            if !self.takes_files(Some(parse::has_files(&body.attachments))) {
                return Ok(false);
            }
        }
        visit(entry, raw)?;
        add(&mut self.report.messages, 1);
        self.report.bytes = self
            .report
            .bytes
            .saturating_add(u64::try_from(raw.len()).unwrap_or(u64::MAX));
        Ok(true)
    }

    /// Whether the filter takes a message, its files aside.
    fn takes(&self, date: i64, from: Option<&Correspondent>, flags: MessageFlags) -> bool {
        let filter = &self.filter;
        filter.since.is_none_or(|since| date >= since)
            && filter.before.is_none_or(|before| date < before)
            && filter.unread.is_none_or(|unread| unread != flags.seen)
            && filter
                .flagged
                .is_none_or(|flagged| flagged == flags.flagged)
            && filter.from.as_deref().is_none_or(|wanted| {
                from.is_some_and(|from| {
                    from.address.as_str().to_lowercase().contains(wanted)
                        || from
                            .name
                            .as_deref()
                            .is_some_and(|name| name.to_lowercase().contains(wanted))
                })
            })
    }

    /// Whether the filter takes a message with these files; one of which it
    /// is not known is taken until its text tells.
    fn takes_files(&self, files: Option<bool>) -> bool {
        self.filter
            .has_attachments
            .zip(files)
            .is_none_or(|(wanted, files)| wanted == files)
    }

    /// What the server says of the messages, in order. When it refuses them
    /// together, each is asked for alone.
    fn heads(&self, server: &ServerMail, ids: &[String]) -> Result<Vec<Head>, Error> {
        let heads = self
            .running
            .patiently(|running| {
                running.ask(
                    server.account,
                    Request::Heads {
                        mailbox: server.mailbox,
                        ids: ids.to_vec(),
                    },
                )
            })
            .and_then(Reply::heads);
        match heads {
            Err(error) if is_unreadable(&error) => {
                if ids.len() <= 1 {
                    log::warn!("a message is left out of an export: {error}");
                    return Ok(vec![Head::Unreadable]);
                }
                let mut heads = Vec::with_capacity(ids.len());
                for id in ids.chunks(1) {
                    heads.extend(self.heads(server, id)?);
                }
                Ok(heads)
            }
            heads => heads,
        }
    }
}

impl Running<'_> {
    /// What `attempt` gives, tried again while its server holds requests back
    /// or, after one has answered, cannot be reached. Without any answer yet
    /// the person is offline and hears so at once.
    fn patiently<T>(&self, attempt: impl Fn(&Self) -> Result<T, Error>) -> Result<T, Error> {
        let mut pauses = PAUSES.into_iter();
        loop {
            self.check()?;
            let remote = match attempt(self) {
                Err(Error::Remote(remote))
                    if match remote.kind {
                        RemoteErrorKind::Unreachable => self.reached.get(),
                        RemoteErrorKind::RateLimited | RemoteErrorKind::Paced => true,
                        _ => false,
                    } =>
                {
                    remote
                }
                outcome => return outcome,
            };
            let Some(pause) = pauses.next() else {
                return Err(remote.into());
            };
            log::info!("an export waits for its server: {remote}");
            self.pause(wait_before_retry(pause, remote.retry_after))?;
        }
    }

    fn pause(&self, mut left: Duration) -> Result<(), Error> {
        while !left.is_zero() {
            self.check()?;
            let step = left.min(STOP_CHECK);
            std::thread::park_timeout(step);
            left = left.saturating_sub(step);
        }
        Ok(())
    }

    fn source(&self, id: MessageId) -> Result<Vec<u8>, Error> {
        let source = |id, location| Request::Source { id, location };
        match self.engine.stored_or_request(id, source)? {
            Stored::Reply(reply) => reply.source(),
            Stored::Missing(account, request) => self.ask(account, request)?.source(),
        }
    }

    fn ask(&self, account: AccountId, request: Request) -> Result<Reply, Error> {
        let reply = self
            .engine
            .shared
            .ask_until_stopped(account, request, self.abandon)?;
        self.reached.set(true);
        Ok(reply)
    }

    fn check(&self) -> Result<(), Error> {
        if self.abandon.is_abandoned() {
            Err(Error::ExportStopped)
        } else {
            Ok(())
        }
    }

    /// Announces how many messages there are to deal with.
    fn count(&mut self, total: usize) -> Result<(), Error> {
        add(&mut self.total, total);
        self.announce()
    }

    fn advance(&mut self, by: usize) -> Result<(), Error> {
        if by == 0 {
            return Ok(());
        }
        add(&mut self.done, by);
        self.announce()
    }

    fn announce(&mut self) -> Result<(), Error> {
        self.check()?;
        let shared = &self.engine.shared;
        let now = Some(shared.clock.now());
        if self.announced == now && self.done < self.total {
            return Ok(());
        }
        self.announced = now;
        shared
            .lock()?
            .publish(Event::ExportProgress(ExportProgress {
                path: self.path.to_owned(),
                done: self.done,
                total: self.total,
            }));
        Ok(())
    }
}

/// What each of `folders` is called in an export of their account, in their
/// order: the stem of its mbox file, or its directory in the Maildir++ tree,
/// empty for the inbox, which is the root. No two differ by case only.
fn folder_names(format: ArchiveFormat, folders: &[StoredMailbox]) -> Vec<String> {
    let mut names: Vec<String> = match format {
        ArchiveFormat::Mbox => folders
            .iter()
            .map(|stored| maildir::mbox_stem(&stored.mailbox.path))
            .collect(),
        ArchiveFormat::Maildir => {
            let inbox = folders
                .iter()
                .find(|stored| stored.mailbox.role == MailboxRole::Inbox);
            let paths: HashSet<&[String]> = folders
                .iter()
                .map(|stored| stored.mailbox.path.as_slice())
                .collect();
            folders
                .iter()
                .map(|stored| {
                    if inbox.is_some_and(|inbox| inbox.mailbox.id == stored.mailbox.id) {
                        return String::new();
                    }
                    // A folder below the inbox is named without it, unless
                    // that is the path of another folder: every folder has a
                    // directory of its own.
                    let relative = inbox
                        .map(|inbox| inbox.mailbox.path.as_slice())
                        .and_then(|prefix| stored.mailbox.path.strip_prefix(prefix))
                        .filter(|rest| !rest.is_empty() && !paths.contains(rest))
                        .unwrap_or(&stored.mailbox.path);
                    maildir::folder_dir(relative)
                })
                .collect()
        }
    };
    maildir::keep_apart(&mut names);
    names
}

/// The folders of the account that hold messages.
fn selectable_folders(
    storage: &dyn Storage,
    account: AccountId,
) -> Result<Vec<StoredMailbox>, Error> {
    storage
        .account(account)?
        .ok_or(Error::AccountNotFound(account))?;
    Ok(storage
        .mailboxes(Some(account))?
        .into_iter()
        .filter(|stored| stored.mailbox.selectable)
        .collect())
}

fn sender(from: Option<&Correspondent>) -> Option<String> {
    from.map(|from| from.address.as_str().to_owned())
}

/// The ids of the folder's messages that match, newest first. They are
/// listed under one lock, so nothing changes between two pages.
fn message_ids(
    storage: &dyn Storage,
    mailbox: MailboxId,
    criteria: &SearchCriteria,
) -> Result<Vec<MessageId>, Error> {
    let mut ids = Vec::new();
    let mut after = None;
    loop {
        let page = storage.search(SearchScope::Mailbox(mailbox), criteria, after, LISTING_PAGE)?;
        let Some(last) = page.last() else {
            return Ok(ids);
        };
        after = Some((last.date, last.id));
        ids.extend(page.iter().map(|summary| summary.id));
    }
}

/// Whether `error`, which asking for one message or folder gave, says
/// nothing of the others: they can still be exported.
fn is_unreadable(error: &Error) -> bool {
    match error {
        Error::MessageBusy(_) | Error::MessageMoved(_) | Error::MailboxUnusable(_) => true,
        Error::Remote(remote) => remote.is_refusal() || remote.kind == RemoteErrorKind::Deferred,
        _ => false,
    }
}
