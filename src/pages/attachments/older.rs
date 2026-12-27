//! Looking through mail that is only on the servers, from the list's footer.
//! What is found joins the list like the files of any other mail.

use fluxmail_proto::{AccountId, ArchiveState};
use nsh_core::prelude::*;

use crate::{
    i18n::tr,
    store::{Message, Store},
    ui::{
        self,
        attachments::{Look, LookStep},
    },
};

#[derive(Clone, Copy)]
pub(super) struct Older {
    store: Store,
    /// The account chosen, or all of them.
    account: Memo<Option<AccountId>>,
    accounts: Memo<Vec<AccountId>>,
}

impl Older {
    pub(super) fn new(store: Store, account: Memo<Option<AccountId>>) -> Self {
        let accounts = computed(move || {
            account
                .get()
                .map_or_else(|| store.account_ids(), |id| vec![id])
        });
        // A look belongs to the accounts it was started for.
        effect(move || {
            let accounts = accounts.get();
            untracked(|| store.stop_archive_scan());
            spawn(store.load_archive_progress(accounts));
        });
        cleanup(move || store.stop_archive_scan());
        Self {
            store,
            account,
            accounts,
        }
    }

    /// Changes when the list should show what a look found: reading it again
    /// after each batch would be for a row or two, so while one runs, only
    /// once the find has doubled (tracked).
    pub(super) fn grown(self) -> (bool, u32) {
        let found = self
            .accounts
            .with(|accounts| self.store.archive_progress(accounts))
            .map_or(0, |progress| progress.found);
        if self.store.scanning_archive() {
            (true, found.checked_ilog2().map_or(0, |power| power + 1))
        } else {
            (false, found)
        }
    }

    pub(super) fn start(self) {
        let refused = self.store.refused_accounts();
        let mut accounts = self.accounts.get_untracked();
        accounts.retain(|id| !refused.contains(id));
        self.store.start_archive_scan(accounts);
    }

    pub(super) fn stop(self) {
        self.store.stop_archive_scan();
    }

    pub(super) fn clear(self) {
        let account = self.account.get_untracked();
        let accounts = self.accounts.get_untracked();
        let store = self.store;
        store.run_operation(async move {
            let sure = ui::confirm_destructive_text(
                tr("attachments.older.clear_title")(),
                tr("attachments.older.clear_detail")(),
                "common.clear",
            )
            .await;
            match sure {
                Ok(true) => {
                    if store.clear_archive(account, accounts).await.is_err() {
                        store.report("notifications.attachment", Message::MailOperation);
                    }
                }
                Err(error) => store.report("notifications.attachment", error),
                Ok(false) => {}
            }
        });
    }

    /// Where the look stands; `None` when no account can be looked through
    /// (tracked).
    pub(super) fn look(self) -> Option<Look> {
        let progress = self
            .accounts
            .with(|accounts| self.store.archive_progress(accounts))?;
        let (examined, found) = (progress.examined, progress.found);
        let total = progress.total.max(examined);
        if self.store.scanning_archive() {
            return Some(Look {
                note: nsh_core::t!(
                    "attachments.older.scanning",
                    examined = examined,
                    total = total,
                    found = found
                ),
                step: Some(LookStep::Stop),
                urgent: true,
            });
        }
        let failed = self.store.archive_scan_failed();
        let (note, step) = match progress.state {
            _ if failed => (
                nsh_core::t!(
                    "attachments.older.failed",
                    examined = examined,
                    found = found
                ),
                Some(LookStep::Resume),
            ),
            ArchiveState::Partial if examined == 0 => (
                nsh_core::t!("attachments.older.intro"),
                Some(LookStep::Start),
            ),
            ArchiveState::Partial => (
                nsh_core::t!(
                    "attachments.older.partial",
                    examined = examined,
                    total = total,
                    found = found
                ),
                Some(LookStep::Resume),
            ),
            ArchiveState::Waiting => (
                nsh_core::t!("attachments.older.waiting"),
                Some(LookStep::Resume),
            ),
            ArchiveState::Full => (
                nsh_core::t!("attachments.older.full", found = found),
                Some(LookStep::Clear),
            ),
            ArchiveState::Complete => (
                if progress.missed > 0 {
                    nsh_core::t!(
                        "attachments.older.complete_missed",
                        missed = progress.missed
                    )
                } else {
                    nsh_core::t!("attachments.older.complete")
                },
                (examined > 0).then_some(LookStep::Clear),
            ),
            ArchiveState::Unsupported => return None,
        };
        Some(Look {
            note,
            step,
            urgent: failed,
        })
    }
}
