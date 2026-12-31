//! Match each import and restore to a single completion event.
//! A retry belongs to one failed transfer result and each set of local
//! candidates belongs to one file in it. No original bytes are retained.

use std::{
    collections::HashMap,
    hash::{BuildHasher, RandomState},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use fluxmail_proto::{
    AccountId, Bytes, Command, ImportCheck, ImportReport, MAX_IMPORT_CHECKS, MailImportSource,
    MailboxId, RestoreReport,
};

use super::{Message, Store, unexpected};

#[derive(Default, Debug, Clone, PartialEq)]
pub(super) struct BatchChecks {
    by_path: HashMap<PathBuf, Vec<ImportCheck>>,
    held: usize,
}

impl BatchChecks {
    pub(super) fn is_empty(&self) -> bool {
        self.held == 0
    }

    pub(super) fn for_path(&self, path: &Path) -> Vec<ImportCheck> {
        self.by_path.get(path).cloned().unwrap_or_default()
    }

    /// A failure before the engine could report any progress (for example
    /// a disconnected disk) leaves a previous attempt's checks intact.
    pub(super) fn observe(&mut self, path: &Path, result: &mut Result<ImportReport, Message>) {
        let Ok(report) = result else { return };
        if let Some(old) = self.by_path.remove(path) {
            self.held = self.held.saturating_sub(old.len());
        }
        let mut checks = std::mem::take(&mut report.checks);
        checks.truncate(MAX_IMPORT_CHECKS.saturating_sub(self.held));
        if report.failure.is_some() && !checks.is_empty() {
            self.held = self.held.saturating_add(checks.len());
            self.by_path.insert(path.to_owned(), checks);
        }
    }
}

/// Distinct across all stores in this process, with a random prefix for
/// other clients. No addresses, paths or file data in the id.
fn request_id() -> Bytes {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
    let prefix = RandomState::new().hash_one(sequence);
    Bytes([prefix.to_le_bytes(), sequence.to_le_bytes()].concat())
}

pub(super) struct WaitingRestore {
    request: Bytes,
    sender: async_channel::Sender<RestoreReport>,
}

impl WaitingRestore {
    fn start() -> (Self, async_channel::Receiver<RestoreReport>) {
        let (sender, receiver) = async_channel::bounded(1);
        (
            Self {
                request: request_id(),
                sender,
            },
            receiver,
        )
    }

    fn deliver(waiting: &mut Option<Self>, report: RestoreReport) {
        if waiting
            .as_ref()
            .is_some_and(|target| report.request.as_ref() == Some(&target.request))
            && let Some(target) = waiting.take()
        {
            target.sender.try_send(report).ok();
        }
    }
}

pub(super) struct WaitingImport {
    request: Bytes,
    account: AccountId,
    mailbox: Option<MailboxId>,
    sender: async_channel::Sender<ImportReport>,
}

impl WaitingImport {
    fn start(
        account: AccountId,
        mailbox: Option<MailboxId>,
    ) -> (Self, async_channel::Receiver<ImportReport>) {
        let (sender, receiver) = async_channel::bounded(1);
        (
            Self {
                request: request_id(),
                account,
                mailbox,
                sender,
            },
            receiver,
        )
    }

    fn deliver(waiting: &mut Option<Self>, report: ImportReport) {
        if waiting.as_ref().is_some_and(|target| {
            report.request.as_ref() == Some(&target.request)
                && target.account == report.account
                && target.mailbox == report.mailbox
        }) && let Some(target) = waiting.take()
        {
            target.sender.try_send(report).ok();
        }
    }
}

impl Store {
    /// Keep the transfer running until the matching report has reached
    /// this store, even when the command's answer arrives here first.
    pub(super) async fn restore_tracked(
        self,
        data: Bytes,
        secret_key_passphrase: Option<String>,
    ) -> Result<RestoreReport, Message> {
        let (waiting, report) = WaitingRestore::start();
        let command = Command::RestoreBackupTracked {
            request: waiting.request.clone(),
            data,
            secret_key_passphrase,
        };
        self.transfers.restored.replace(Some(waiting));
        if let Err(error) = self.send(command).await {
            self.transfers.restored.replace(None);
            return Err(error);
        }
        report.recv().await.map_err(|_| unexpected())
    }

    pub(in crate::store) fn backup_restored(self, report: RestoreReport) {
        self.transfers
            .restored
            .with(|waiting| WaitingRestore::deliver(waiting, report));
    }

    /// Each source and each retry gets a fresh id. A delayed or duplicate
    /// event must not populate another file's retry checks.
    pub(super) async fn import(
        self,
        source: MailImportSource,
        checks: Vec<ImportCheck>,
    ) -> Result<ImportReport, Message> {
        let (account, mailbox) = match &source {
            MailImportSource::Reviewed { destination, .. } => {
                (destination.account, Some(destination.mailbox))
            }
            MailImportSource::File { mailbox, .. } | MailImportSource::Maildir { mailbox, .. } => (
                self.account_of(*mailbox).ok_or(Message::NotFound)?,
                Some(*mailbox),
            ),
            MailImportSource::MaildirTree { account, .. }
            | MailImportSource::Pop3MaildirTree { account, .. } => (*account, None),
        };
        let (waiting, report) = WaitingImport::start(account, mailbox);
        let command = Command::ImportMailTracked {
            request: waiting.request.clone(),
            source,
            checks,
        };
        self.transfers.imported.replace(Some(waiting));
        if let Err(error) = self.send(command).await {
            self.transfers.imported.replace(None);
            return Err(error);
        }
        report.recv().await.map_err(|_| unexpected())
    }

    pub(in crate::store) fn mail_imported(self, report: ImportReport) {
        self.transfers
            .imported
            .with(|waiting| WaitingImport::deliver(waiting, report));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fluxmail_proto::{Failure, FailureKind, MessageId};

    fn interrupted(count: u32) -> Result<ImportReport, Message> {
        let mailbox = MailboxId::new(13);
        Ok(ImportReport {
            request: None,
            local_inbox: None,
            account: AccountId::new(1),
            mailbox: Some(mailbox),
            stored: count,
            skipped: 0,
            left_out: 0,
            unconfirmed: 0,
            checks: (0..count)
                .map(|position| ImportCheck {
                    position,
                    mailbox,
                    message: MessageId::new(i64::from(position) + 1),
                })
                .collect(),
            failure: Some(Failure::new(FailureKind::Unavailable, "disk")),
        })
    }

    #[test]
    fn a_restore_consumes_one_matching_report_and_ignores_other_clients_and_replays() {
        let (one, first) = WaitingRestore::start();
        let (two, second) = WaitingRestore::start();
        let ours = RestoreReport {
            request: Some(one.request.clone()),
            contacts: 2,
            ..RestoreReport::default()
        };
        let theirs = RestoreReport {
            request: Some(two.request.clone()),
            failure: Some(Failure::new(FailureKind::Unavailable, "disk")),
            ..RestoreReport::default()
        };
        let mut first_wait = Some(one);
        let mut second_wait = Some(two);
        for event in [RestoreReport::default(), theirs.clone(), theirs.clone()] {
            WaitingRestore::deliver(&mut first_wait, event.clone());
            WaitingRestore::deliver(&mut second_wait, event);
        }
        assert!(first.try_recv().is_err());
        assert_eq!(second.try_recv().unwrap(), theirs);
        assert!(second.try_recv().is_err());
        WaitingRestore::deliver(&mut first_wait, ours.clone());
        assert_eq!(first.try_recv().unwrap(), ours);
        WaitingRestore::deliver(&mut first_wait, ours);
        assert!(first.try_recv().is_err());
        let (next, retry) = WaitingRestore::start();
        let retried = RestoreReport {
            request: Some(next.request.clone()),
            ..RestoreReport::default()
        };
        let mut retry_wait = Some(next);
        WaitingRestore::deliver(&mut retry_wait, theirs);
        assert!(retry.try_recv().is_err());
        WaitingRestore::deliver(&mut retry_wait, retried.clone());
        assert_eq!(retry.try_recv().unwrap(), retried);
    }

    #[test]
    fn simultaneous_imports_of_the_same_folder_ignore_other_clients_and_late_duplicates() {
        let legacy = interrupted(3).unwrap();
        for mailbox in [legacy.mailbox, None] {
            let start = || WaitingImport::start(legacy.account, mailbox);
            let (one, first) = start();
            let (two, second) = start();
            let mut report = legacy.clone();
            report.mailbox = mailbox;
            let ours = ImportReport {
                request: Some(one.request.clone()),
                ..report.clone()
            };
            let theirs = ImportReport {
                request: Some(two.request.clone()),
                stored: 99,
                ..report.clone()
            };
            let mut first_wait = Some(one);
            let mut second_wait = Some(two);
            for event in [
                report,
                ImportReport {
                    account: AccountId::new(2),
                    ..ours.clone()
                },
                ImportReport {
                    mailbox: Some(MailboxId::new(23)),
                    ..ours.clone()
                },
                theirs.clone(),
                theirs.clone(),
            ] {
                WaitingImport::deliver(&mut first_wait, event.clone());
                WaitingImport::deliver(&mut second_wait, event);
            }
            assert!(first.try_recv().is_err());
            assert_eq!(second.try_recv().unwrap(), theirs);
            assert!(second.try_recv().is_err());
            WaitingImport::deliver(&mut first_wait, ours.clone());
            assert_eq!(first.try_recv().unwrap(), ours);

            let (next, retry) = start();
            let retried = ImportReport {
                request: Some(next.request.clone()),
                failure: None,
                checks: Vec::new(),
                ..ours.clone()
            };
            let mut retry_wait = Some(next);
            WaitingImport::deliver(&mut retry_wait, ours);
            assert!(retry.try_recv().is_err());
            WaitingImport::deliver(&mut retry_wait, retried.clone());
            assert_eq!(retry.try_recv().unwrap(), retried);
        }
    }

    #[test]
    fn retry_checks_share_one_budget_and_never_cross_files_with_the_same_name() {
        let mut batch = BatchChecks::default();
        let first = Path::new("one/archive.mbox");
        let second = Path::new("two/archive.mbox");
        let budget = u32::try_from(MAX_IMPORT_CHECKS).unwrap();
        batch.observe(first, &mut interrupted(budget - 1));
        assert!(batch.for_path(second).is_empty());
        batch.observe(second, &mut interrupted(7));
        assert_eq!(batch.held, MAX_IMPORT_CHECKS);
        assert_eq!(batch.for_path(second).len(), 1);
        batch.observe(first, &mut Err(Message::NotFound));
        assert_eq!(batch.for_path(first).len(), MAX_IMPORT_CHECKS - 1);
        let mut finished = interrupted(0).unwrap();
        finished.failure = None;
        batch.observe(first, &mut Ok(finished));
        assert!(batch.for_path(first).is_empty());
        assert_eq!(batch.held, 1);
    }
}
