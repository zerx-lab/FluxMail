//! Moving settings and mail in and out as files, and the folders' cleanup
//! rules.
//!
//! One transfer runs at a time and belongs to the store, not to the page that
//! started it: leaving settings neither stops it nor loses its result. Only
//! an export can be stopped once it runs: it changes no mail.

#[cfg(test)]
mod export_tests;
mod files;
mod pop3;
pub(crate) mod preview;
mod retry;

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    rc::Rc,
    time::Duration,
};

use fluxmail_proto::{
    AccountId, ArchiveFilter, ArchiveFormat, ArchiveScope, ArchiveSource, BackupExport,
    BackupIssue, BackupReason, Bytes, Command, EmailAddress, ExportProgress, ExportReport,
    ExportRequest, ExportSource as MailSource, FailureKind, ImportCheck, ImportReport,
    MailImportSource, Mailbox, MailboxId, MailboxRole, MessageId, Pop3MaildirInbox, Query,
    RecordArchive, RecordImport, RecordStateCounts, Response, RestoreReport, RetentionAction,
    RetentionPolicy, ServerSettings,
};
use nsh_core::{platform::Os, prelude::*};

use super::{Message, Store, describe, message};
use crate::{mail_security::sanitize_filename, picked_file::PickedFile};
use retry::{BatchChecks, WaitingImport, WaitingRestore};

pub(crate) use files::{BackupFile, write_file, write_private};

/// How often the size of a running export is read, and a stop the engine may
/// have missed is repeated.
const PROGRESS_INTERVAL: Duration = Duration::from_secs(1);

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
    /// How many messages an export has dealt with and has in all, once it
    /// knows.
    pub(crate) counted: Option<(u32, u32)>,
    /// Whether the person stopped the export.
    pub(crate) stopping: bool,
    /// Publication cannot be cancelled once the backup is being replaced.
    pub(crate) publishing: bool,
    /// What the engine calls the export: the path it writes to.
    path: Option<String>,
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
        preserved: bool,
        /// What the backup lacks.
        issues: Vec<BackupIssue>,
    },
    Restored(RestoreReport),
    RecordsSaved {
        path: PathBuf,
        written: u32,
        skipped: u32,
        states: RecordStateCounts,
    },
    RecordsImported {
        tasks: usize,
        expenses: usize,
        kept: u32,
        unmatched: u32,
        expired: u32,
        states: RecordStateCounts,
        answered: u32,
        outside_sent: u32,
        unverified_recipients: u32,
    },
    Exported {
        path: PathBuf,
        preserved: bool,
        report: ExportReport,
        source: ArchiveSource,
        selection: bool,
    },
    Imported {
        messages: u32,
        /// Messages the folder had already.
        skipped: u32,
        /// Messages of the files that were not recognised as mail.
        left_out: u32,
        /// Messages that came in though the folder may have them already.
        unconfirmed: u32,
        /// Whether the server gets the messages at the next sync.
        uploads: bool,
        /// The separate destination for a restored POP3 inbox.
        local_inbox: Option<String>,
        failed: Vec<ImportFailure>,
        retry: Option<ImportRetry>,
    },
}

impl TransferOutcome {
    /// One sentence for the screen and the notification.
    pub(crate) fn summary(&self) -> String {
        match self {
            Self::BackedUp {
                path,
                preserved: true,
                ..
            } => {
                nsh_core::t!("data.backup.safety.copy", file = file_name(path).as_ref())
            }
            Self::BackedUp { issues, .. } if incomplete_backup(issues) => {
                nsh_core::t!("data.backup.safety.partial")
            }
            Self::BackedUp { .. } => nsh_core::t!("data.backup.done"),
            Self::RecordsSaved { written, .. } => {
                nsh_core::t!("data.records.saved", written = *written)
            }
            Self::RecordsImported {
                tasks: 0,
                expenses: 0,
                states,
                ..
            } => {
                let count = states.set_aside + states.snoozed + states.reply_reminders;
                if count == 0 {
                    nsh_core::t!("data.records.no_changes")
                } else {
                    nsh_core::t!("data.records.state.applied", count = count)
                }
            }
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
            Self::Exported {
                path,
                preserved: true,
                report,
                ..
            } if report.unlisted > 0 => {
                nsh_core::t!(
                    "data.export.archive.incomplete_copy",
                    file = file_name(path).as_ref(),
                    messages = report.messages
                )
            }
            Self::Exported {
                path,
                preserved: true,
                report,
                ..
            } => {
                nsh_core::t!(
                    "data.export.archive.copy",
                    file = file_name(path).as_ref(),
                    messages = report.messages,
                    missing = report.unreadable.saturating_add(report.skipped)
                )
            }
            Self::Exported { report, .. } if report.unreadable > 0 || report.skipped > 0 => {
                nsh_core::t!(
                    "data.export.archive.partial",
                    messages = report.messages,
                    missing = report.unreadable.saturating_add(report.skipped)
                )
            }
            Self::Exported {
                report,
                selection: true,
                ..
            } => {
                nsh_core::t!("data.export.archive.selected", messages = report.messages)
            }
            Self::Exported { report, .. } if report.folders == 0 => {
                nsh_core::t!("data.export.done_messages", messages = report.messages)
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

/// What an export writes. The `to` of [`Store::export_archive`] is the file for
/// `FolderFile` and `Messages`, and a parent folder for the others.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ExportSource {
    Messages(Vec<MessageId>),
    FolderFile {
        mailbox: MailboxId,
        filter: ArchiveFilter,
    },
    FolderMaildir(MailboxId),
    Account {
        account: AccountId,
        format: ArchiveFormat,
    },
}

/// What an export takes and writes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MailExport {
    pub(crate) source: MailSource,
    pub(crate) filter: fluxmail_proto::ExportFilter,
    pub(crate) format: ArchiveFormat,
    /// Whether mail that is only on the server comes along.
    pub(crate) server: bool,
}

impl MailExport {
    /// Whether it writes one file; any other fills a new folder.
    pub(crate) fn is_one_file(&self) -> bool {
        self.format == ArchiveFormat::Mbox && !matches!(self.source, MailSource::Account(_))
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum ImportSource<File = PickedFile> {
    /// mbox and eml files.
    Files {
        files: Vec<File>,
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
        /// Once a POP3 import has made progress, even a retry must use
        /// the same local folder, independent of the current selection.
        local_inbox: Option<Pop3MaildirInbox>,
    },
}

/// Only desktop paths can be reopened. A phone's picker hands over a
/// temporary copy which is gone by the time the result is shown.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ImportRetry {
    source: ImportSource<PathBuf>,
    account: AccountId,
    address: EmailAddress,
    checks: BatchChecks,
}

impl ImportRetry {
    /// The current destination, provided the original account and folder
    /// still exist. Changing the picker cannot redirect a retry.
    pub(crate) fn destination(&self, store: Store) -> Option<(EmailAddress, Option<Mailbox>)> {
        let valid = store.accounts.with(|accounts| {
            accounts
                .iter()
                .any(|known| known.id == self.account && known.address == self.address)
        });
        if !valid {
            return None;
        }
        let folder = match &self.source {
            ImportSource::MaildirTree {
                local_inbox: Some(inbox),
                ..
            } => {
                if !store.valid_pop3_inbox(self.account, inbox) {
                    return None;
                }
                None
            }
            ImportSource::MaildirTree { .. } => None,
            ImportSource::Files { mailbox, .. } | ImportSource::Maildir { mailbox, .. } => {
                Some(store.managed_folder(*mailbox)?)
            }
        };
        if folder
            .as_ref()
            .is_some_and(|folder| folder.account != self.account || !folder.selectable)
        {
            return None;
        }
        Some((self.address.clone(), folder))
    }

    pub(crate) fn is_maildir(&self) -> bool {
        !matches!(self.source, ImportSource::Files { .. })
    }

    pub(crate) fn has_checks(&self) -> bool {
        !self.checks.is_empty()
    }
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
    imported: Stored<Option<WaitingImport>>,
    restored: Stored<Option<WaitingRestore>>,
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
            restored: stored(None),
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

/// Settings the server manages can be read back from it after signing in.
fn incomplete_backup(issues: &[BackupIssue]) -> bool {
    issues
        .iter()
        .any(|issue| issue.reason != BackupReason::ServerManaged)
}

/// Never replace a backup with an empty mbox or offer an empty tree as a
/// successful export, even if every message disappeared after selection.
fn ensure_written(report: &ExportReport, source: ArchiveSource) -> Result<(), Message> {
    if report.messages > 0 {
        return Ok(());
    }
    Err(Message::Label(
        if source == ArchiveSource::LocalOnly && report.unreadable > 0 {
            "data.export.archive.no_originals"
        } else if report.unreadable > 0 || report.skipped > 0 {
            "data.export.archive.gone"
        } else {
            "data.export.none"
        },
    ))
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
                counted: None,
                stopping: false,
                publishing: false,
                path: None,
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

    /// Reads the size of `path`, which the engine calls `name`, until export
    /// `id` ends. A stop pressed before the engine began the export found
    /// nothing to stop, so it is sent again.
    fn follow_export(self, id: u64, path: PathBuf, name: String) {
        self.run_operation(async move {
            loop {
                timer(PROGRESS_INTERVAL).await;
                let Some(stopping) = self.stopping(id) else {
                    return;
                };
                if stopping {
                    self.send_stop(name.clone()).await;
                }
                let path = path.clone();
                let Ok(written) = blocking(move || files::size(&path)).await else {
                    return;
                };
                self.update_transfer(id, |progress| progress.written = written);
            }
        });
    }

    fn check_record_source(
        self,
        account: AccountId,
        epoch: u64,
        archive: &RecordArchive,
    ) -> Result<(), Message> {
        let current = self.sender_epoch(account) == epoch
            && self.accounts.with_untracked(|accounts| {
                accounts.iter().any(|a| {
                    a.id == account
                        && archive
                            .mailbox
                            .as_ref()
                            .is_none_or(|mailbox| *mailbox == a.mailbox_fingerprint())
                })
            });
        if !current {
            return Err(Message::Label("data.records.source_changed"));
        }
        Ok(())
    }

    pub(crate) async fn record_parts(
        self,
        account: AccountId,
        epoch: u64,
    ) -> Result<Vec<RecordArchive>, Message> {
        match self.query_raw(Query::RecordArchiveParts(account)).await {
            Ok(Response::RecordArchiveParts(parts)) if !parts.is_empty() => {
                let first = parts.first().ok_or(Message::MailOperation)?;
                self.check_record_source(account, epoch, first)?;
                if parts.iter().any(|part| part.mailbox != first.mailbox) {
                    return Err(Message::Label("data.records.source_changed"));
                }
                Ok(parts)
            }
            Ok(_) => Err(Message::MailOperation),
            Err(error) if error.kind == FailureKind::InvalidInput => {
                Err(Message::Label("data.records.copy.limit"))
            }
            Err(error) if error.kind == FailureKind::Conflict => {
                Err(Message::Label("data.records.wait_mailbox"))
            }
            Err(error) => Err(describe(&error)),
        }
    }

    pub(crate) async fn record_archive(
        self,
        account: AccountId,
        epoch: u64,
    ) -> Result<RecordArchive, Message> {
        match self.query_raw(Query::RecordArchive(account)).await {
            Ok(Response::RecordArchive(archive)) => {
                self.check_record_source(account, epoch, &archive)?;
                Ok(archive)
            }
            Ok(_) => Err(Message::MailOperation),
            Err(error) if error.kind == FailureKind::InvalidInput => {
                Err(Message::Label("data.records.limit"))
            }
            Err(error) if error.kind == FailureKind::Conflict => {
                Err(Message::Label("data.records.wait_mailbox"))
            }
            Err(error) => Err(describe(&error)),
        }
    }

    /// Confirmation and the destination picker can stay open across edits,
    /// syncs or an account removal. Compare the actual reviewed contents,
    /// including notes and deadlines that can change without changing counts.
    pub(crate) async fn verify_record_archive(
        self,
        account: AccountId,
        epoch: u64,
        reviewed: &RecordArchive,
    ) -> Result<(), Message> {
        if &self.record_archive(account, epoch).await? != reviewed {
            return Err(Message::Label("data.records.state.export_changed"));
        }
        Ok(())
    }

    pub(crate) fn save_record_archive(
        self,
        account: AccountId,
        epoch: u64,
        path: PathBuf,
        archive: RecordArchive,
    ) {
        self.run_transfer(
            TransferJob::Records,
            SharedString::default(),
            move |_| async move {
                self.verify_record_archive(account, epoch, &archive).await?;
                let target = path.clone();
                disk(move || files::write_private(&target, &archive.data)).await?;
                Ok(Some(TransferOutcome::RecordsSaved {
                    path,
                    written: archive.written,
                    skipped: archive.skipped,
                    states: archive.states,
                }))
            },
        );
    }

    pub(crate) async fn open_views(
        self,
        path: PathBuf,
    ) -> Result<super::view_transfer::Review, Message> {
        let data = PickedFile::new(path).read(files::read_views).await??;
        super::view_transfer::Review::import(self, &data).await
    }

    pub(crate) async fn open_record_archive(
        self,
        path: PathBuf,
    ) -> Result<(Bytes, RecordImport), Message> {
        let data = PickedFile::new(path).read(files::read_records).await??;
        self.review_records(data, "data.records.invalid").await
    }

    pub(crate) async fn pasted_records(
        self,
        text: String,
    ) -> Result<(Bytes, RecordImport), Message> {
        if !u32::try_from(text.len()).is_ok_and(|len| len <= fluxmail_proto::RECORD_ARCHIVE_LIMIT) {
            return Err(Message::Label("data.records.paste.limit"));
        }
        let text = text.trim().trim_start_matches('\u{feff}');
        if text.is_empty() {
            return Err(Message::Label("data.records.paste.empty"));
        }
        self.review_records(
            Bytes(text.as_bytes().to_vec()),
            "data.records.paste.invalid",
        )
        .await
    }

    async fn review_records(
        self,
        data: Bytes,
        invalid: &'static str,
    ) -> Result<(Bytes, RecordImport), Message> {
        match self
            .query_raw(Query::RecordImportPreview(data.clone()))
            .await
        {
            Ok(Response::RecordImportPreview(preview)) => Ok((data, preview)),
            Ok(_) => Err(Message::MailOperation),
            Err(error) if error.kind == FailureKind::InvalidInput => Err(Message::Label(invalid)),
            Err(error) if error.kind == FailureKind::Conflict => {
                Err(Message::Label("data.records.wait_mailbox"))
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
                    states: RecordStateCounts::of(
                        expected.additions.iter().map(|a| a.state.clone()),
                    ),
                    answered: expected.answered,
                    outside_sent: expected.outside_sent,
                    unverified_recipients: expected.unverified_recipients,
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

    /// Whether export `id` is being stopped; `None` once it has ended.
    fn stopping(self, id: u64) -> Option<bool> {
        self.transfers.running.with_untracked(|running| {
            running
                .as_ref()
                .filter(|now| now.id == id)
                .map(|now| now.stopping)
        })
    }

    async fn send_stop(self, path: String) {
        if let Err(error) = self.send(Command::StopExport { path }).await {
            log::warn!("an export could not be stopped: {}", error.text());
        }
    }

    /// Ends the running export; what it wrote so far goes.
    pub(crate) fn stop_export(self) {
        let mut name = None;
        self.transfers.running.update(|running| {
            if let Some(now) = running
                .as_mut()
                .filter(|now| now.job == TransferJob::Export && !now.publishing)
            {
                now.stopping = true;
                name.clone_from(&now.path);
            }
        });
        if let Some(name) = name {
            self.run_operation(self.send_stop(name));
        }
    }

    pub(super) fn export_progressed(self, progress: &ExportProgress) {
        self.transfers.running.update(|running| {
            if let Some(now) = running
                .as_mut()
                .filter(|now| now.path.as_ref() == Some(&progress.path))
            {
                now.counted = Some((progress.done, progress.total));
            }
        });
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
                let partial = incomplete_backup(&issues);
                let written = disk(move || files::write_backup(&target, &data.0, partial)).await?;
                Ok(Some(TransferOutcome::BackedUp {
                    preserved: written != path,
                    path: written,
                    issues,
                }))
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
                match self
                    .restore_tracked(backup.data, secret_key_passphrase)
                    .await
                {
                    Ok(report) => {
                        ended(Ok(()))?;
                        Ok(Some(TransferOutcome::Restored(report)))
                    }
                    Err(message) => {
                        ended(Err(message))?;
                        Ok(None)
                    }
                }
            },
        );
    }

    /// Write a selection or filtered folder to one staged mbox, or a whole
    /// account or Maildir to its own new directory. Progress and completion
    /// outlive the page that chose the destination.
    pub(crate) fn export_archive(
        self,
        from: ExportSource,
        source: ArchiveSource,
        name: SharedString,
        to: PathBuf,
    ) {
        let (scope, format) = match from {
            ExportSource::Messages(ids) => (ArchiveScope::Messages(ids), ArchiveFormat::Mbox),
            ExportSource::FolderFile { mailbox, filter } => (
                ArchiveScope::Mailbox { mailbox, filter },
                ArchiveFormat::Mbox,
            ),
            ExportSource::FolderMaildir(mailbox) => (
                ArchiveScope::Mailbox {
                    mailbox,
                    filter: ArchiveFilter::All,
                },
                ArchiveFormat::Maildir,
            ),
            ExportSource::Account { account, format } => (ArchiveScope::Account(account), format),
        };
        let selection = matches!(scope, ArchiveScope::Messages(_));

        let one_file = format == ArchiveFormat::Mbox && !matches!(scope, ArchiveScope::Account(_));
        self.start_export(name, to, source, selection, one_file, move |path| {
            Query::ExportArchive {
                scope,
                format,
                source,
                path,
            }
        });
    }

    /// Exports mail to the file `to`, or into a new folder below it when the
    /// export [fills one](MailExport::is_one_file).
    pub(crate) fn export_mail(self, export: MailExport, name: SharedString, to: PathBuf) {
        let one_file = export.is_one_file();
        // Even without walking the server for older messages, this query
        // may fetch originals missing from this device.
        self.start_export(
            name,
            to,
            ArchiveSource::FetchMissing,
            false,
            one_file,
            move |path| {
                Query::ExportMail(ExportRequest {
                    source: export.source,
                    filter: export.filter,
                    format: export.format,
                    server: export.server,
                    path,
                })
            },
        );
    }

    /// Both routes publish a completed result only. A partial file gets a
    /// fresh name when replacing the previous backup would lose mail.
    fn start_export(
        self,
        name: SharedString,
        to: PathBuf,
        source: ArchiveSource,
        selection: bool,
        one_file: bool,
        query: impl FnOnce(String) -> Query + 'static,
    ) {
        self.run_transfer(TransferJob::Export, name.clone(), move |id| async move {
            let path = {
                let to = to.clone();
                disk(move || {
                    if one_file {
                        files::stage(&to)
                    } else {
                        let name = sanitize_filename(Some(name.as_ref()), "mail").name;
                        files::new_folder(&to, &name)
                    }
                })
                .await?
            };
            let exported = self.write_export(id, query, &path).await;
            let stopped = self.stopping(id) == Some(true);
            // A staged file is created by the engine, not by stage(). On
            // failure it cleans its own file. An existing path could belong
            // to another writer. Only the directory was created here.
            let owned = !one_file || exported.is_ok();
            let checked = exported.and_then(|report| {
                ensure_written(&report, source)?;
                Ok(report)
            });
            if stopped || checked.is_err() {
                if owned {
                    disk(move || {
                        files::discard(&path);
                        Ok(())
                    })
                    .await?;
                }
                if stopped {
                    self.notifications.done(nsh_core::t!("data.export.stopped"));
                    return Ok(None);
                }
                return checked.map(|_| None);
            }
            let report = checked?;
            let path = if one_file {
                self.update_transfer(id, |now| now.publishing = true);
                let target = to.clone();
                let partial = report.skipped > 0 || report.unreadable > 0 || report.unlisted > 0;
                disk(move || files::commit_archive(&path, &target, partial)).await?
            } else {
                path
            };
            let preserved = one_file && path != to;
            Ok(Some(TransferOutcome::Exported {
                path,
                preserved,
                report,
                source,
                selection,
            }))
        });
    }

    async fn write_export(
        self,
        id: u64,
        query: impl FnOnce(String) -> Query,
        path: &Path,
    ) -> Result<ExportReport, Message> {
        let name = path_text(path)?;
        if self.stopping(id) == Some(true) {
            return Err(Message::Label("data.export.stopped"));
        }
        // The engine registers the actual output, never the previous backup
        // we may replace after successful publication.
        self.update_transfer(id, |now| now.path = Some(name.clone()));
        self.follow_export(id, path.to_owned(), name.clone());
        let query = query(name);
        let archive = matches!(query, Query::ExportArchive { .. });
        match self.request(query).await? {
            Response::ExportMail(report) if !archive => Ok(report),
            Response::ExportArchive(report) if archive => Ok(report),
            _ => Err(unexpected()),
        }
    }

    /// Imports mail. Keep a desktop retry only for the files which did not
    /// finish, including their original target. Never retain the mail bytes.
    pub(crate) fn import_mail(self, source: ImportSource, name: SharedString) {
        self.import_with_checks(source, name, BatchChecks::default());
    }

    fn import_with_checks(self, source: ImportSource, name: SharedString, mut checks: BatchChecks) {
        let account = match &source {
            ImportSource::Files { mailbox, .. } | ImportSource::Maildir { mailbox, .. } => {
                self.account_of(*mailbox)
            }
            ImportSource::MaildirTree { account, .. } => Some(*account),
        };
        let owner = account.and_then(|account| {
            self.accounts.with_untracked(|accounts| {
                accounts
                    .iter()
                    .find(|known| known.id == account)
                    .map(|known| (account, known.address.clone()))
            })
        });
        let desktop = !matches!(os(), Os::Ios | Os::Android);
        let previous = self.transfers.last.get_untracked();
        self.run_transfer(TransferJob::Import, name, move |id| async move {
            let (retry, ended) = match source {
                ImportSource::Files { files, mailbox } => {
                    let mut ended = Vec::with_capacity(files.len());
                    let mut failed = Vec::new();
                    let mut seen = HashSet::new();
                    for file in files {
                        let path = file.path().to_owned();
                        if !seen.insert(path.clone()) {
                            continue;
                        }
                        let mut result = self
                            .import_file(id, file, mailbox, checks.for_path(&path))
                            .await;
                        checks.observe(&path, &mut result);
                        let name = file_name(&path);
                        if !result.as_ref().is_ok_and(|report| report.failure.is_none()) {
                            failed.push(path);
                        }
                        ended.push((name, result));
                    }
                    (
                        ImportSource::Files {
                            files: failed,
                            mailbox,
                        },
                        ended,
                    )
                }
                ImportSource::Maildir { path, mailbox } => {
                    let mut result = self
                        .import_directory(
                            id,
                            &path,
                            checks.for_path(&path),
                            files::count_maildir,
                            |path| MailImportSource::Maildir { mailbox, path },
                        )
                        .await;
                    checks.observe(&path, &mut result);
                    let name = file_name(&path);
                    (
                        ImportSource::Maildir { path, mailbox },
                        vec![(name, result)],
                    )
                }
                ImportSource::MaildirTree {
                    path,
                    account,
                    mut local_inbox,
                } => {
                    let mut result = match self
                        .import_tree(id, &path, account, checks.for_path(&path), &mut local_inbox)
                        .await
                    {
                        Ok(Some(report)) => Ok(report),
                        Ok(None) => {
                            // Cancellation is not a failed import. In particular
                            // keep the receipt and checks of a cancelled retry.
                            self.transfers.last.set(previous);
                            return Ok(None);
                        }
                        Err(reason) => Err(reason),
                    };
                    checks.observe(&path, &mut result);
                    let name = file_name(&path);
                    (
                        ImportSource::MaildirTree {
                            path,
                            account,
                            local_inbox,
                        },
                        vec![(name, result)],
                    )
                }
            };
            let (mut messages, mut skipped, mut unconfirmed) = (0_u32, 0_u32, 0_u32);
            let mut left_out = 0_u32;
            let mut failed = Vec::new();
            for (name, result) in ended {
                let (stored, reason) = match result {
                    Ok(report) => {
                        messages = messages.saturating_add(report.stored);
                        skipped = skipped.saturating_add(report.skipped);
                        left_out = left_out.saturating_add(report.left_out);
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
            let local_inbox = match &retry {
                ImportSource::MaildirTree { local_inbox, .. } => {
                    local_inbox.as_ref().map(|target| target.name.clone())
                }
                _ => None,
            };
            let retry =
                owner
                    .filter(|_| desktop && !failed.is_empty())
                    .map(|(account, address)| ImportRetry {
                        account,
                        address,
                        source: retry,
                        checks,
                    });
            Ok(Some(TransferOutcome::Imported {
                messages,
                skipped,
                left_out,
                unconfirmed,
                local_inbox,
                uploads: account.is_some_and(|account| self.keeps_mail_on_server(account)),
                failed,
                retry,
            }))
        });
    }

    /// Revalidate against the exact result the person clicked, even if a
    /// different transfer completed in another view in the meantime.
    pub(crate) fn retry_import(self, result: &Rc<TransferResult>) {
        let current = self
            .transfers
            .last
            .with_untracked(|last| last.as_ref().is_some_and(|last| Rc::ptr_eq(last, result)));
        let Ok(TransferOutcome::Imported {
            retry: Some(retry), ..
        }) = &result.result
        else {
            return;
        };
        if !current || matches!(os(), Os::Ios | Os::Android) {
            return;
        }
        let Some((address, folder)) = untracked(|| retry.destination(self)) else {
            return;
        };
        let name = folder.map_or_else(|| address.to_string(), |folder| folder.path.join(" / "));
        let source = match retry.source.clone() {
            ImportSource::Files { files, mailbox } => ImportSource::Files {
                files: PickedFile::all(files),
                mailbox,
            },
            ImportSource::Maildir { path, mailbox } => ImportSource::Maildir { path, mailbox },
            ImportSource::MaildirTree {
                path,
                account,
                local_inbox,
            } => ImportSource::MaildirTree {
                path,
                account,
                local_inbox,
            },
        };
        self.import_with_checks(source, name.into(), retry.checks.clone());
    }

    async fn import_directory(
        self,
        id: u64,
        path: &Path,
        checks: Vec<ImportCheck>,
        count: fn(&Path) -> Result<u32, Message>,
        source: impl FnOnce(String) -> MailImportSource,
    ) -> Result<ImportReport, Message> {
        let text = path_text(path)?;
        let path = path.to_owned();
        let found = disk(move || count(&path)).await?;
        self.update_transfer(id, |progress| progress.messages = Some(found));
        self.import(source(text), checks).await
    }

    async fn import_file(
        self,
        id: u64,
        file: PickedFile,
        mailbox: MailboxId,
        checks: Vec<ImportCheck>,
    ) -> Result<ImportReport, Message> {
        let file = file.read(files::read_mail).await??;
        self.update_transfer(id, |progress| {
            progress.messages = Some(progress.messages.unwrap_or(0).saturating_add(file.messages));
        });
        self.import(
            MailImportSource::File {
                mailbox,
                format: file.format,
                data: file.data,
            },
            checks,
        )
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

    /// Preview with the same clock and protection rules used by the timer.
    pub(crate) async fn retention_matches(
        self,
        policy: RetentionPolicy,
    ) -> Result<(usize, bool), Message> {
        match self.request(Query::RetentionPreview(policy)).await? {
            Response::RetentionPreview { count, more } => Ok((
                usize::try_from(count).map_err(|_| Message::MailOperation)?,
                more,
            )),
            _ => Err(Message::MailOperation),
        }
    }

    pub(crate) async fn set_retention(self, policy: RetentionPolicy) -> Result<(), Message> {
        self.send(Command::SetRetention { policy }).await
    }

    pub(crate) async fn remove_retention(self, mailbox: MailboxId) -> Result<(), Message> {
        self.send(Command::RemoveRetention { mailbox }).await
    }
}
