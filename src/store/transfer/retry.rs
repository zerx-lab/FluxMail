//! A retry belongs to one failed transfer result and each set of local
//! candidates belongs to one file in it. No original bytes are retained.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

use fluxmail_proto::{
    AccountId, Command, ImportCheck, ImportReport, MAX_IMPORT_CHECKS, MailImportSource, MailboxId,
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

pub(super) struct WaitingImport {
    account: AccountId,
    mailbox: Option<MailboxId>,
    sender: async_channel::Sender<ImportReport>,
}

impl Store {
    /// Other protocol clients can import concurrently. Only a report for
    /// this destination can populate retry state or finish our transfer.
    pub(super) async fn import(
        self,
        source: MailImportSource,
        checks: Vec<ImportCheck>,
    ) -> Result<ImportReport, Message> {
        let (account, mailbox) = match &source {
            MailImportSource::File { mailbox, .. } | MailImportSource::Maildir { mailbox, .. } => (
                self.account_of(*mailbox).ok_or(Message::NotFound)?,
                Some(*mailbox),
            ),
            MailImportSource::MaildirTree { account, .. } => (*account, None),
        };
        let command = if checks.is_empty() {
            match source {
                MailImportSource::File {
                    mailbox,
                    format,
                    data,
                } => Command::ImportMessages {
                    mailbox,
                    format,
                    data,
                },
                MailImportSource::Maildir { mailbox, path } => {
                    Command::ImportMaildir { mailbox, path }
                }
                MailImportSource::MaildirTree { account, path } => {
                    Command::ImportMaildirTree { account, path }
                }
            }
        } else {
            Command::RetryMailImport { source, checks }
        };
        let (sender, report) = async_channel::bounded(1);
        self.transfers.imported.replace(Some(WaitingImport {
            account,
            mailbox,
            sender,
        }));
        if let Err(error) = self.send(command).await {
            self.transfers.imported.replace(None);
            return Err(error);
        }
        report.recv().await.map_err(|_| unexpected())
    }

    pub(in crate::store) fn mail_imported(self, report: ImportReport) {
        self.transfers.imported.with(|waiting| {
            if waiting.as_ref().is_some_and(|target| {
                target.account == report.account && target.mailbox == report.mailbox
            }) && let Some(target) = waiting.take()
            {
                target.sender.try_send(report).ok();
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fluxmail_proto::{Failure, FailureKind, MessageId};

    fn interrupted(count: u32) -> Result<ImportReport, Message> {
        let mailbox = MailboxId::new(13);
        Ok(ImportReport {
            account: AccountId::new(1),
            mailbox: Some(mailbox),
            stored: count,
            skipped: 0,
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
