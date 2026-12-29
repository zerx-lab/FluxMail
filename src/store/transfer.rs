//! Moving settings and mail in and out as files, and the folders' cleanup
//! rules.
//!
//! One transfer runs at a time and belongs to the store, not to the page that
//! started it: leaving settings neither stops it nor loses its result. The
//! engine has no way to stop a transfer once it runs, so none is offered.

mod files;

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    rc::Rc,
    time::Duration,
};

use fluxmail_proto::{
    AccountId, ArchiveFormat, BackupExport, BackupIssue, Bytes, Command, ExportReport, FailureKind,
    ImportReport, MailboxId, MailboxRole, MessageFormat, MessageId, MessageSummary, Query,
    RecordArchive, RecordImport, Response, RestoreReport, RetentionAction, RetentionPolicy, Search,
    SearchCriteria, SearchScope, ServerSettings,
};
use nsh_core::prelude::*;

use super::{Message, Store, describe, message};
use crate::{mail_security::sanitize_filename, picked_file::PickedFile};

pub(crate) use files::{BackupFile, write_file, write_private};

/// How often the size of a running export is read.
const PROGRESS_INTERVAL: Duration = Duration::from_secs(1);

/// How many matches one search page asks for.
const MATCH_PAGE: u32 = 500;

const DAY_SECS: u32 = 86_400;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TransferJob {
    Backup,
    Restore,
    Records,
    Export,
    Import,
}

impl TransferJob {
    /// The locale key that says the job failed.
    pub(crate) fn failure(self) -> &'static str {
        match self {
            Self::Backup => "data.backup.failed",
            Self::Restore => "data.restore.failed",
            Self::Records => "data.records.failed",
            Self::Export => "data.export.failed",
            Self::Import => "data.import.failed",
        }
    }
}

/// The transfer that runs now.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct TransferProgress {
    id: u64,
    pub(crate) job: TransferJob,
    /// The folder or account it is about; empty for settings.
    pub(crate) subject: SharedString,
    /// Bytes an export wrote so far.
    pub(crate) written: u64,
    /// Messages an import brings, once they are counted.
    pub(crate) messages: Option<u32>,
}

/// A file or folder that an import did not bring in, or not all of it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ImportFailure {
    pub(crate) name: SharedString,
    /// Messages of it that came in before it failed, and stay.
    pub(crate) stored: u32,
    pub(crate) reason: Message,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum TransferOutcome {
    BackedUp {
        path: PathBuf,
        /// What the backup lacks.
        issues: Vec<BackupIssue>,
    },
    Restored(RestoreReport),
    RecordsSaved {
        path: PathBuf,
        written: u32,
        skipped: u32,
    },
    RecordsImported {
        tasks: usize,
        expenses: usize,
        kept: u32,
        unmatched: u32,
        expired: u32,
    },
    Exported {
        path: PathBuf,
        report: ExportReport,
    },
    Imported {
        messages: u32,
        /// Messages the folder had already.
        skipped: u32,
        /// Messages that came in though the folder may have them already.
        unconfirmed: u32,
        /// Whether the server gets the messages at the next sync.
        uploads: bool,
        failed: Vec<ImportFailure>,
    },
}

impl TransferOutcome {
    /// One sentence for the screen and the notification.
    pub(crate) fn summary(&self) -> String {
        match self {
            Self::BackedUp { .. } => nsh_core::t!("data.backup.done"),
            Self::RecordsSaved { written, .. } => {
                nsh_core::t!("data.records.saved", written = *written)
            }
            Self::RecordsImported {
                tasks: 0,
                expenses: 0,
                ..
            } => nsh_core::t!("data.records.no_changes"),
            Self::RecordsImported {
                tasks, expenses, ..
            } => nsh_core::t!(
                "data.records.imported",
                tasks = *tasks,
                expenses = *expenses
            ),
            Self::Restored(report) if report.failure.is_some() => {
                nsh_core::t!("data.restore.stopped")
            }
            Self::Restored(report) => {
                nsh_core::t!("data.restore.done", accounts = report.accounts.len())
            }
            Self::Exported { report, .. } => nsh_core::t!(
                "data.export.done",
                messages = report.messages,
                folders = report.folders
            ),
            Self::Imported { .. } if self.refusal().is_some() => {
                nsh_core::t!(TransferJob::Import.failure())
            }
            Self::Imported {
                messages, failed, ..
            } if !failed.is_empty() => {
                nsh_core::t!("data.import.partial", messages = messages)
            }
            Self::Imported { messages, .. } => {
                nsh_core::t!("data.import.done", messages = messages)
            }
        }
    }

    /// Why nothing at all came in, for an import of files that all failed.
    fn refusal(&self) -> Option<Message> {
        match self {
            Self::Imported {
                messages: 0,
                skipped: 0,
                failed,
                ..
            } => match failed.as_slice() {
                [] => None,
                [only] => Some(only.reason.clone()),
                _ => Some(Message::Label("data.import.none")),
            },
            _ => None,
        }
    }

    /// The file or folder it wrote.
    pub(crate) fn path(&self) -> Option<&Path> {
        match self {
            Self::BackedUp { path, .. }
            | Self::RecordsSaved { path, .. }
            | Self::Exported { path, .. } => Some(path),
            Self::Restored(_) | Self::RecordsImported { .. } | Self::Imported { .. } => None,
        }
    }
}

/// How the last transfer ended.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct TransferResult {
    pub(crate) job: TransferJob,
    pub(crate) result: Result<TransferOutcome, Message>,
}

/// Which messages of a folder an export takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ExportFilter {
    All,
    Unread,
    Starred,
}

/// What an export writes. The `to` of [`Store::export_mail`] is the file for
/// `FolderFile`, and the folder that gets a new one for the others.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ExportSource {
    FolderFile {
        mailbox: MailboxId,
        filter: ExportFilter,
    },
    FolderMaildir(MailboxId),
    Account {
        account: AccountId,
        format: ArchiveFormat,
    },
}

#[derive(Debug)]
pub(crate) enum ImportSource {
    /// mbox and eml files.
    Files {
        files: Vec<PickedFile>,
        mailbox: MailboxId,
    },
    Maildir {
        path: PathBuf,
        mailbox: MailboxId,
    },
    /// A Maildir for every folder of an account.
    MaildirTree {
        path: PathBuf,
        account: AccountId,
    },
}

/// The store's transfer state.
#[derive(Clone, Copy)]
pub(super) struct Transfers {
    running: Signal<Option<TransferProgress>>,
    last: Signal<Option<Rc<TransferResult>>>,
    next_id: Stored<u64>,
    /// Pages that show transfers; without one a notification tells the end.
    pages: Stored<usize>,
    /// Where the running import waits for what it did.
    imported: Stored<Option<async_channel::Sender<ImportReport>>>,
    policies: Signal<Option<Vec<RetentionPolicy>>>,
    /// Counts the engine's policy events: an answer asked for before one is
    /// older than it.
    policy_events: Stored<u64>,
}

impl Transfers {
    pub(super) fn new() -> Self {
        Self {
            running: signal(None),
            last: signal(None),
            next_id: stored(0),
            pages: stored(0),
            imported: stored(None),
            policies: signal(None),
            policy_events: stored(0),
        }
    }
}

/// Runs `work` off the engine thread.
async fn disk<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, Message> + Send + 'static,
) -> Result<T, Message> {
    blocking(work)
        .await
        .map_err(|error| Message::Internal(error.to_string()))?
}

/// The engine takes paths as text.
fn path_text(path: &Path) -> Result<String, Message> {
    path.to_str()
        .map(str::to_owned)
        .ok_or(Message::Label("data.path_unsupported"))
}

fn file_name(path: &Path) -> SharedString {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
        .into()
}

fn unexpected() -> Message {
    Message::Internal("the engine gave another answer than asked for".to_owned())
}

impl Store {
    /// The running transfer (tracked).
    pub(crate) fn transfer(self) -> Option<TransferProgress> {
        self.transfers.running.get()
    }

    pub(crate) fn transferring(self) -> bool {
        self.transfers.running.with(Option::is_some)
    }

    /// How the last transfer ended, until it is dismissed (tracked).
    pub(crate) fn last_transfer(self) -> Option<Rc<TransferResult>> {
        self.transfers.last.get()
    }

    pub(crate) fn dismiss_transfer(self) {
        self.transfers.last.set(None);
    }

    /// The current surface shows how transfers end, for as long as it lives.
    pub(crate) fn show_transfers(self) {
        self.transfers
            .pages
            .with(|pages| *pages = pages.saturating_add(1));
        cleanup(move || {
            self.transfers
                .pages
                .try_with(|pages| *pages = pages.saturating_sub(1));
        });
    }

    fn run_transfer<F>(
        self,
        job: TransferJob,
        subject: SharedString,
        work: impl FnOnce(u64) -> F + 'static,
    ) where
        F: Future<Output = Result<Option<TransferOutcome>, Message>> + 'static,
    {
        if self.transfers.running.with_untracked(Option::is_some) {
            return;
        }
        let id = self.transfers.next_id.with(|next| {
            *next = next.wrapping_add(1);
            *next
        });
        batch(|| {
            self.transfers.last.set(None);
            self.transfers.running.set(Some(TransferProgress {
                id,
                job,
                subject,
                written: 0,
                messages: None,
            }));
        });
        self.run_operation(async move {
            let result = work(id).await;
            batch(|| {
                self.transfers.running.set(None);
                match result {
                    Ok(Some(outcome)) => self.settle_transfer(job, Ok(outcome)),
                    Ok(None) => {}
                    Err(message) => self.settle_transfer(job, Err(message)),
                }
            });
        });
    }

    fn settle_transfer(self, job: TransferJob, result: Result<TransferOutcome, Message>) {
        if self.transfers.pages.get() == 0 {
            match &result {
                Ok(TransferOutcome::Restored(RestoreReport {
                    failure: Some(failure),
                    ..
                })) => self.report("data.restore.stopped", describe(failure)),
                Ok(outcome) => match outcome.refusal() {
                    Some(message) => self.report(job.failure(), message),
                    None => self.notifications.done(outcome.summary()),
                },
                Err(message) => self.report(job.failure(), message.clone()),
            }
        }
        self.transfers
            .last
            .set(Some(Rc::new(TransferResult { job, result })));
    }

    fn update_transfer(self, id: u64, change: impl FnOnce(&mut TransferProgress)) {
        self.transfers.running.update(|running| {
            if let Some(progress) = running.as_mut().filter(|progress| progress.id == id) {
                change(progress);
            }
        });
    }

    /// Reads the size of `path` until transfer `id` ends: the engine tells
    /// no progress of its own.
    fn follow_size(self, id: u64, path: PathBuf) {
        self.run_operation(async move {
            loop {
                timer(PROGRESS_INTERVAL).await;
                let current = self
                    .transfers
                    .running
                    .with_untracked(|running| running.as_ref().is_some_and(|now| now.id == id));
                if !current {
                    return;
                }
                let path = path.clone();
                let Ok(written) = blocking(move || files::size(&path)).await else {
                    return;
                };
                self.update_transfer(id, |progress| progress.written = written);
            }
        });
    }

    pub(crate) async fn record_archive(self, account: AccountId) -> Result<RecordArchive, Message> {
        match self.query_raw(Query::RecordArchive(account)).await {
            Ok(Response::RecordArchive(archive)) => Ok(archive),
            Ok(_) => Err(Message::MailOperation),
            Err(error) if error.kind == FailureKind::InvalidInput => {
                Err(Message::Label("data.records.limit"))
            }
            Err(error) => Err(describe(&error)),
        }
    }

    pub(crate) fn save_record_archive(self, path: PathBuf, archive: RecordArchive) {
        self.run_transfer(
            TransferJob::Records,
            SharedString::default(),
            move |_| async move {
                let target = path.clone();
                disk(move || files::write_private(&target, &archive.data)).await?;
                Ok(Some(TransferOutcome::RecordsSaved {
                    path,
                    written: archive.written,
                    skipped: archive.skipped,
                }))
            },
        );
    }

    pub(crate) async fn open_record_archive(
        self,
        path: PathBuf,
    ) -> Result<(Bytes, RecordImport), Message> {
        let data = PickedFile::new(path).read(files::read_records).await??;
        match self
            .query_raw(Query::RecordImportPreview(data.clone()))
            .await
        {
            Ok(Response::RecordImportPreview(preview)) => Ok((data, preview)),
            Ok(_) => Err(Message::MailOperation),
            Err(error) if error.kind == FailureKind::InvalidInput => {
                Err(Message::Label("data.records.invalid"))
            }
            Err(error) => Err(describe(&error)),
        }
    }

    pub(crate) fn import_records(self, data: Bytes, expected: RecordImport) {
        self.run_transfer(
            TransferJob::Records,
            SharedString::default(),
            move |_| async move {
                let outcome = TransferOutcome::RecordsImported {
                    tasks: expected.additions.iter().filter(|a| a.task).count(),
                    expenses: expected.additions.iter().filter(|a| a.expense).count(),
                    kept: expected.kept,
                    unmatched: expected.unmatched,
                    expired: expected.expired_reminders,
                };
                if !expected.additions.is_empty() {
                    self.send(Command::ImportRecords { data, expected })
                        .await
                        .map_err(|message| match message {
                            Message::Conflict => Message::Label("data.records.changed"),
                            message => message,
                        })?;
                }
                Ok(Some(outcome))
            },
        );
    }

    /// Saves the settings to `path`; secret keys only with a passphrase.
    pub(crate) fn back_up(self, path: PathBuf, secret_key_passphrase: Option<String>) {
        self.run_transfer(
            TransferJob::Backup,
            SharedString::default(),
            move |_| async move {
                let Response::ExportBackup(BackupExport { data, issues }) = self
                    .request(Query::ExportBackup {
                        secret_key_passphrase,
                    })
                    .await?
                else {
                    return Err(unexpected());
                };
                let target = path.clone();
                disk(move || files::write_private(&target, &data.0)).await?;
                Ok(Some(TransferOutcome::BackedUp { path, issues }))
            },
        );
    }

    /// Reads a chosen backup without restoring any of it.
    pub(crate) async fn open_backup(self, path: PathBuf) -> Result<BackupFile, Message> {
        PickedFile::new(path).read(files::read_backup).await?
    }

    /// Whether an account of a backup is here already (tracked).
    pub(crate) fn has_address(self, address: &fluxmail_proto::EmailAddress) -> bool {
        self.accounts.with(|accounts| {
            accounts.iter().any(|account| {
                account
                    .address
                    .as_str()
                    .eq_ignore_ascii_case(address.as_str())
            })
        })
    }

    /// Restores a backup. What it did arrives as an event, in order with the
    /// events of its changes. `ended` hears how the command ended and hands
    /// back a failure it cannot show itself, which is then the transfer's.
    pub(crate) fn restore_backup(
        self,
        backup: BackupFile,
        secret_key_passphrase: Option<String>,
        ended: impl FnOnce(Result<(), Message>) -> Result<(), Message> + 'static,
    ) {
        self.run_transfer(
            TransferJob::Restore,
            SharedString::default(),
            move |_| async move {
                let result = self
                    .send(Command::RestoreBackup {
                        data: backup.data,
                        secret_key_passphrase,
                    })
                    .await;
                ended(result)?;
                Ok(None)
            },
        );
    }

    pub(super) fn backup_restored(self, report: RestoreReport) {
        self.settle_transfer(TransferJob::Restore, Ok(TransferOutcome::Restored(report)));
    }

    /// Exports mail; `name` is the folder's or account's, for the screen and
    /// for a new folder's name.
    pub(crate) fn export_mail(self, source: ExportSource, name: SharedString, to: PathBuf) {
        self.run_transfer(TransferJob::Export, name.clone(), move |id| async move {
            let (path, report) = match source {
                ExportSource::FolderFile { mailbox, filter } => {
                    let report = self.export_file(id, mailbox, filter, &to).await?;
                    (to, report)
                }
                ExportSource::FolderMaildir(mailbox) => {
                    self.export_folder(id, &name, to, |path| Query::ExportMailbox {
                        mailbox,
                        format: ArchiveFormat::Maildir,
                        path,
                    })
                    .await?
                }
                ExportSource::Account { account, format } => {
                    self.export_folder(id, &name, to, |path| Query::ExportAccount {
                        account,
                        format,
                        path,
                    })
                    .await?
                }
            };
            Ok(Some(TransferOutcome::Exported { path, report }))
        });
    }

    async fn export_file(
        self,
        id: u64,
        mailbox: MailboxId,
        filter: ExportFilter,
        to: &Path,
    ) -> Result<ExportReport, Message> {
        let target = to.to_owned();
        let criteria = match filter {
            ExportFilter::All => {
                let staged = disk({
                    let target = target.clone();
                    move || files::stage(&target)
                })
                .await?;
                self.follow_size(id, staged.clone());
                let exported = match path_text(&staged) {
                    Ok(path) => {
                        self.export_report(Query::ExportMailbox {
                            mailbox,
                            format: ArchiveFormat::Mbox,
                            path,
                        })
                        .await
                    }
                    Err(message) => Err(message),
                };
                return disk(move || match exported {
                    Ok(report) => files::commit(&staged, &target).map(|()| report),
                    Err(message) => {
                        files::discard(&staged);
                        Err(message)
                    }
                })
                .await;
            }
            ExportFilter::Unread => SearchCriteria {
                unread: Some(true),
                ..SearchCriteria::default()
            },
            ExportFilter::Starred => SearchCriteria {
                flagged: Some(true),
                ..SearchCriteria::default()
            },
        };
        let (messages, _) = self
            .matching(mailbox, criteria, usize::MAX, |_| true)
            .await?;
        if messages.is_empty() {
            return Err(Message::Label("data.export.none"));
        }
        let count = u32::try_from(messages.len()).unwrap_or(u32::MAX);
        let Response::ExportMessages(data) = self
            .request(Query::ExportMessages {
                messages,
                format: MessageFormat::Mbox,
            })
            .await?
        else {
            return Err(unexpected());
        };
        let bytes = u64::try_from(data.0.len()).unwrap_or(u64::MAX);
        disk(move || files::write_private(&target, &data.0)).await?;
        Ok(ExportReport {
            folders: 1,
            messages: count,
            skipped: 0,
            unreadable: 0,
            bytes,
        })
    }

    /// Exports into a new folder below `parent`, which goes when the export
    /// fails.
    async fn export_folder(
        self,
        id: u64,
        name: &str,
        parent: PathBuf,
        query: impl FnOnce(String) -> Query,
    ) -> Result<(PathBuf, ExportReport), Message> {
        let name = sanitize_filename(Some(name), "mail").name;
        let path = disk(move || files::new_folder(&parent, &name)).await?;
        self.follow_size(id, path.clone());
        let exported = match path_text(&path) {
            Ok(text) => self.export_report(query(text)).await,
            Err(message) => Err(message),
        };
        match exported {
            Ok(report) => Ok((path, report)),
            Err(message) => {
                disk(move || {
                    files::discard(&path);
                    Ok(())
                })
                .await?;
                Err(message)
            }
        }
    }

    async fn export_report(self, query: Query) -> Result<ExportReport, Message> {
        match self.request(query).await? {
            Response::ExportMailbox(report) | Response::ExportAccount(report) => Ok(report),
            _ => Err(unexpected()),
        }
    }

    /// Imports mail; `name` is the target folder's or account's.
    pub(crate) fn import_mail(self, source: ImportSource, name: SharedString) {
        self.run_transfer(TransferJob::Import, name, move |id| async move {
            let (account, ended) = match source {
                ImportSource::Files { files, mailbox } => {
                    let mut ended = Vec::with_capacity(files.len());
                    for file in files {
                        let name = file_name(file.path());
                        ended.push((name, self.import_file(id, file, mailbox).await));
                    }
                    (self.account_of(mailbox), ended)
                }
                ImportSource::Maildir { path, mailbox } => {
                    let (name, text) = (file_name(&path), path_text(&path)?);
                    let found = disk(move || files::count_maildir(&path)).await?;
                    self.update_transfer(id, |progress| progress.messages = Some(found));
                    let report = self
                        .import(Command::ImportMaildir {
                            mailbox,
                            path: text,
                        })
                        .await?;
                    (self.account_of(mailbox), vec![(name, Ok(report))])
                }
                ImportSource::MaildirTree { path, account } => {
                    let (name, text) = (file_name(&path), path_text(&path)?);
                    let found = disk(move || files::count_maildir_tree(&path)).await?;
                    self.update_transfer(id, |progress| progress.messages = Some(found));
                    let report = self
                        .import(Command::ImportMaildirTree {
                            account,
                            path: text,
                        })
                        .await?;
                    (Some(account), vec![(name, Ok(report))])
                }
            };
            let (mut messages, mut skipped, mut unconfirmed) = (0_u32, 0_u32, 0_u32);
            let mut failed = Vec::new();
            for (name, result) in ended {
                let (stored, reason) = match result {
                    Ok(report) => {
                        messages = messages.saturating_add(report.stored);
                        skipped = skipped.saturating_add(report.skipped);
                        unconfirmed = unconfirmed.saturating_add(report.unconfirmed);
                        let reason = report.failure.as_ref().map(message::failure);
                        (report.stored, reason)
                    }
                    Err(reason) => (0, Some(reason)),
                };
                if let Some(reason) = reason {
                    failed.push(ImportFailure {
                        name,
                        stored,
                        reason,
                    });
                }
            }
            if messages == 0 && skipped == 0 && failed.is_empty() {
                return Ok(None);
            }
            Ok(Some(TransferOutcome::Imported {
                messages,
                skipped,
                unconfirmed,
                uploads: account.is_some_and(|account| self.keeps_mail_on_server(account)),
                failed,
            }))
        });
    }

    /// Runs an import command and waits for its one report, which comes as an
    /// event and may be handled after the answer.
    async fn import(self, command: Command) -> Result<ImportReport, Message> {
        let (sender, report) = async_channel::bounded(1);
        self.transfers
            .imported
            .with(|waiting| *waiting = Some(sender));
        self.send(command).await?;
        report.recv().await.map_err(|_| unexpected())
    }

    pub(super) fn mail_imported(self, report: ImportReport) {
        if let Some(waiting) = self.transfers.imported.with(Option::take) {
            // An import that no longer waits needs no report.
            waiting.try_send(report).ok();
        }
    }

    async fn import_file(
        self,
        id: u64,
        file: PickedFile,
        mailbox: MailboxId,
    ) -> Result<ImportReport, Message> {
        let file = file.read(files::read_mail).await??;
        self.update_transfer(id, |progress| {
            progress.messages = Some(progress.messages.unwrap_or(0).saturating_add(file.messages));
        });
        self.import(Command::ImportMessages {
            mailbox,
            format: file.format,
            data: file.data,
        })
        .await
    }

    fn account_of(self, mailbox: MailboxId) -> Option<AccountId> {
        self.mailboxes.with_untracked(|folders| {
            folders
                .iter()
                .find(|folder| folder.id == mailbox)
                .map(|folder| folder.account)
        })
    }

    /// Whether imported mail goes up to the account's server. A POP3 server
    /// takes none.
    fn keeps_mail_on_server(self, account: AccountId) -> bool {
        self.accounts.with_untracked(|accounts| {
            accounts
                .iter()
                .find(|known| known.id == account)
                .and_then(|known| known.settings.as_ref())
                .is_some_and(|settings| !matches!(settings, ServerSettings::Pop3(_)))
        })
    }

    /// The folder's messages that match and that `keep` accepts, at most
    /// about `cap`, and whether there may be more.
    async fn matching(
        self,
        mailbox: MailboxId,
        criteria: SearchCriteria,
        cap: usize,
        keep: impl Fn(&MessageSummary) -> bool,
    ) -> Result<(Vec<MessageId>, bool), Message> {
        let mut found = Vec::new();
        let mut cursor = None;
        loop {
            let page = self
                .search_page(Search {
                    scope: SearchScope::Mailbox(mailbox),
                    criteria: criteria.clone(),
                    remote: false,
                    limit: MATCH_PAGE,
                    cursor,
                })
                .await?;
            found.extend(
                page.messages
                    .iter()
                    .filter(|message| keep(message))
                    .map(|message| message.id),
            );
            cursor = page.next;
            if cursor.is_none() || found.len() >= cap {
                return Ok((found, cursor.is_some()));
            }
        }
    }

    /// The cleanup rules; `None` until they are loaded (tracked).
    pub(crate) fn retention(self) -> Option<Vec<RetentionPolicy>> {
        self.transfers.policies.get()
    }

    pub(crate) async fn load_retention(self) -> Result<(), Message> {
        let before = self.transfers.policy_events.get();
        let Response::RetentionPolicies(policies) = self.request(Query::RetentionPolicies).await?
        else {
            return Err(unexpected());
        };
        if self.transfers.policy_events.get() == before {
            self.transfers.policies.set(Some(policies));
        }
        Ok(())
    }

    pub(super) fn retention_changed(self, policies: Vec<RetentionPolicy>) {
        self.transfers
            .policy_events
            .with(|events| *events = events.wrapping_add(1));
        self.transfers.policies.set(Some(policies));
    }

    /// The folder the action moves the folder's mail to, `None` when it moves
    /// none; or why it cannot clean the folder, as a locale key (tracked).
    /// `archive` is the folder the person chose to archive in: it goes before
    /// the server's own, as it does for the engine and the Archive button.
    pub(crate) fn retention_target(
        self,
        mailbox: MailboxId,
        action: RetentionAction,
        archive: Option<MailboxId>,
    ) -> Result<Option<MailboxId>, &'static str> {
        self.mailboxes.with(|folders| {
            let Some(source) = folders.iter().find(|folder| folder.id == mailbox) else {
                return Ok(None);
            };
            let account = source.account;
            let own = || {
                folders
                    .iter()
                    .filter(move |folder| folder.account == account)
            };
            let with_role = |role| {
                own()
                    .find(|folder| folder.role == role && folder.selectable)
                    .map(|folder| folder.id)
            };
            let (target, missing) = match action {
                RetentionAction::Delete => return Ok(None),
                RetentionAction::Trash => {
                    (with_role(MailboxRole::Trash), "data.retention.no_trash")
                }
                RetentionAction::Archive if source.role == MailboxRole::Archive => {
                    return Err("data.retention.same_folder");
                }
                RetentionAction::Archive => (
                    own()
                        .find(|folder| Some(folder.id) == archive && folder.can_be_archive())
                        .map(|folder| folder.id)
                        .or_else(|| with_role(MailboxRole::Archive))
                        .or_else(|| with_role(MailboxRole::All)),
                    "data.retention.no_archive",
                ),
            };
            match target {
                None => Err(missing),
                Some(target) if target == mailbox => Err("data.retention.same_folder"),
                Some(target) => Ok(Some(target)),
            }
        })
    }

    /// How many messages the policy takes now, and whether there are more
    /// than were counted. It takes what the engine's cleanup takes: nothing
    /// put by for later, a message back from a snooze by the time it came
    /// back, and in Trash by the time a message got there.
    pub(crate) async fn retention_matches(
        self,
        policy: RetentionPolicy,
    ) -> Result<(usize, bool), Message> {
        let in_trash = self.mailboxes.with_untracked(|folders| {
            folders
                .iter()
                .any(|folder| folder.id == policy.mailbox && folder.role == MailboxRole::Trash)
        });
        let age = policy.older_than_days.saturating_mul(DAY_SECS);
        let cutoff = crate::ui::now_seconds()
            .map(|now| now.saturating_sub(i64::from(age)).saturating_add(1));
        let saved_before = cutoff.filter(|_| in_trash);
        let awaiting_reply: HashSet<MessageId> = self.reply_reminders.with_untracked(|reminders| {
            reminders
                .iter()
                .filter(|reminder| !reminder.fired)
                .map(|reminder| reminder.message)
                .collect()
        });
        let criteria = SearchCriteria {
            older_than: saved_before.is_none().then_some(age),
            saved_before,
            unread: policy.only_read.then_some(false),
            flagged: policy.skip_flagged.then_some(false),
            ..SearchCriteria::default()
        };
        let (messages, more) = self
            .matching(policy.mailbox, criteria, 1000, |message| {
                message.snoozed_until.is_none()
                    && message
                        .returned_at
                        .is_none_or(|at| cutoff.is_none_or(|cutoff| at < cutoff))
                    && !message.set_aside
                    && !message.pinned
                    && !awaiting_reply.contains(&message.id)
            })
            .await?;
        Ok((messages.len(), more))
    }

    pub(crate) async fn set_retention(self, policy: RetentionPolicy) -> Result<(), Message> {
        self.send(Command::SetRetention { policy }).await
    }

    pub(crate) async fn remove_retention(self, mailbox: MailboxId) -> Result<(), Message> {
        self.send(Command::RemoveRetention { mailbox }).await
    }
}
