//! Looking through mail that is only on the servers for the files it holds.
//!
//! One look runs at a time. The engine does a batch per question and records
//! how far it came, so a look can end after any of them: nothing has to be
//! undone, and the next one goes on from there.

use std::collections::HashMap;
use std::time::Duration;

use fluxmail_proto::{
    AccountId, ArchiveProgress, ArchiveState, ArchivedId, AttachmentMatch, Command, Failure,
    FailureKind, Query, Response,
};
use nsh_core::prelude::*;

use super::Store;

/// Between two batches, for whatever else the account has to do.
const PAUSE: Duration = Duration::from_millis(250);

/// How long to wait after each failure in a row that may pass. One more ends
/// the look.
const BACKOFF: [Duration; 3] = [
    Duration::from_secs(5),
    Duration::from_secs(15),
    Duration::from_secs(60),
];

#[derive(Clone, Copy)]
pub(super) struct ArchiveScans {
    progress: Signal<HashMap<AccountId, ArchiveProgress>>,
    running: Signal<bool>,
    failed: Signal<bool>,
    /// Counts starts and stops: a loop that finds another number ends.
    turn: Stored<u64>,
}

impl ArchiveScans {
    pub(super) fn new() -> Self {
        Self {
            progress: signal(HashMap::new()),
            running: signal(false),
            failed: signal(false),
            turn: stored(0),
        }
    }

    fn next_turn(self) -> u64 {
        let turn = self.turn.get().wrapping_add(1);
        self.turn.replace(turn);
        turn
    }
}

impl Store {
    /// How far the old mail of these accounts was looked through, taken
    /// together (tracked). `None` when none of them can be.
    pub(crate) fn archive_progress(self, accounts: &[AccountId]) -> Option<ArchiveProgress> {
        self.archive_scans.progress.with(|known| {
            accounts
                .iter()
                .filter_map(|id| known.get(id))
                .filter(|progress| progress.state != ArchiveState::Unsupported)
                .copied()
                .reduce(together)
        })
    }

    /// Whether a look is under way (tracked).
    pub(crate) fn scanning_archive(self) -> bool {
        self.archive_scans.running.get()
    }

    /// Whether the last look ended with a failure (tracked).
    pub(crate) fn archive_scan_failed(self) -> bool {
        self.archive_scans.failed.get()
    }

    /// Reads how far earlier looks came. Asks no server.
    pub(crate) async fn load_archive_progress(self, accounts: Vec<AccountId>) {
        for account in accounts {
            if let Ok(Response::AttachmentArchive(progress)) =
                self.query_raw(Query::AttachmentArchive { account }).await
            {
                self.note_archive(account, progress);
            }
        }
    }

    /// Looks through the old mail of the accounts, one after the other, until
    /// nothing is left, it fails or [`stop_archive_scan`](Self::stop_archive_scan).
    pub(crate) fn start_archive_scan(self, accounts: Vec<AccountId>) {
        let scans = self.archive_scans;
        let turn = scans.next_turn();
        batch(|| {
            scans.running.set(true);
            scans.failed.set(false);
        });
        self.run_operation(async move {
            let mut failed = false;
            for account in accounts {
                match self.scan_account_archive(account, turn).await {
                    Ok(()) => {}
                    Err(failure) => {
                        log::warn!("cannot look through old mail: {}", failure.message);
                        failed = true;
                    }
                }
                if scans.turn.get() != turn {
                    return;
                }
            }
            batch(|| {
                scans.running.set(false);
                scans.failed.set(failed);
            });
        });
    }

    /// Ends the look after the batch under way.
    pub(crate) fn stop_archive_scan(self) {
        self.archive_scans.next_turn();
        self.archive_scans.running.set(false);
    }

    async fn scan_account_archive(self, account: AccountId, turn: u64) -> Result<(), Failure> {
        let mut waits = BACKOFF.into_iter();
        while self.archive_scans.turn.get() == turn {
            let pause = match self
                .query_raw(Query::ScanAttachmentArchive { account })
                .await
            {
                Ok(Response::ScanAttachmentArchive(progress)) => {
                    self.note_archive(account, progress);
                    if progress.state != ArchiveState::Partial {
                        return Ok(());
                    }
                    waits = BACKOFF.into_iter();
                    PAUSE
                }
                Ok(_) => return Ok(()),
                Err(failure) => {
                    let passing = matches!(
                        failure.kind,
                        FailureKind::Unavailable | FailureKind::RateLimited
                    );
                    match waits.next().filter(|_| passing) {
                        Some(wait) => wait,
                        None => return Err(failure),
                    }
                }
            };
            timer(pause).await;
        }
        Ok(())
    }

    /// Stores one message found in old mail and lists its files; `None` when
    /// its server has it no more.
    pub(crate) async fn open_archived(
        self,
        id: ArchivedId,
    ) -> Result<Option<AttachmentMatch>, Failure> {
        match self.query_raw(Query::OpenArchived { id }).await? {
            Response::OpenArchived(message) => Ok(message),
            _ => Ok(None),
        }
    }

    /// Forgets what was found in old mail and frees its room.
    pub(crate) async fn clear_archive(
        self,
        account: Option<AccountId>,
        accounts: Vec<AccountId>,
    ) -> Result<(), Failure> {
        self.stop_archive_scan();
        self.send_raw(Command::ClearAttachmentArchive { account })
            .await?;
        self.load_archive_progress(accounts).await;
        Ok(())
    }

    fn note_archive(self, account: AccountId, progress: ArchiveProgress) {
        self.archive_scans.progress.update(|known| {
            known.insert(account, progress);
        });
    }
}

/// Two accounts as one: there is more while either has more.
fn together(a: ArchiveProgress, b: ArchiveProgress) -> ArchiveProgress {
    let rank = |state| match state {
        ArchiveState::Partial => 4,
        ArchiveState::Waiting => 3,
        ArchiveState::Full => 2,
        ArchiveState::Complete => 1,
        ArchiveState::Unsupported => 0,
    };
    ArchiveProgress {
        state: if rank(a.state) >= rank(b.state) {
            a.state
        } else {
            b.state
        },
        examined: a.examined.saturating_add(b.examined),
        total: a.total.saturating_add(b.total),
        missed: a.missed.saturating_add(b.missed),
        found: a.found.saturating_add(b.found),
        oldest: a.oldest.into_iter().chain(b.oldest).min(),
    }
}
