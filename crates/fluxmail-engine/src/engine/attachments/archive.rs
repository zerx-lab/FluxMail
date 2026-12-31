//! Looking through the mail that is only on an account's server, a batch per
//! call. Nothing runs between the calls: whoever wants more asks again, and
//! what a person asks of the account meanwhile goes in between.

use fluxmail_proto::{
    AccountId, ArchiveProgress, ArchiveState, ArchivedId, AttachmentFilter, AttachmentGroup,
    AttachmentMatch, MailboxRole, MessageSummary, ServerSettings,
};

use super::{Engine, Local, Scan, batches};
use crate::driver::{Archived, Request};
use crate::{ARCHIVE_LIMIT, ArchiveCoverage, Error, Storage, StoredMailbox};

/// How many messages a batch examines: one listing and one request for the
/// structures of those with files.
const BATCH: u32 = 100;

/// The mailboxes to look through with how far each was, the inbox first;
/// `None` when the account's server cannot be: POP3 tells of a message's
/// files only by sending all of it. One that is stored to its oldest message
/// has nothing to look for.
///
/// Over Gmail's own interface All Mail holds what every label does, and what
/// has none. Elsewhere it would list what the other mailboxes do again.
#[expect(
    clippy::type_complexity,
    reason = "one caller-local pair, not worth a name"
)]
fn places(
    storage: &dyn Storage,
    account: AccountId,
) -> Result<Option<Vec<(StoredMailbox, Option<ArchiveCoverage>)>>, Error> {
    let settings = storage
        .account(account)?
        .ok_or(Error::AccountNotFound(account))?
        .settings;
    let labels = match settings {
        Some(ServerSettings::Gmail(_)) => true,
        Some(ServerSettings::Imap(_) | ServerSettings::Graph(_) | ServerSettings::Jmap(_)) => false,
        Some(ServerSettings::Pop3(_)) | None => return Ok(None),
    };
    let mut stored = storage.mailboxes(Some(account))?;
    stored.retain(|stored| {
        !stored.local
            && stored.mailbox.selectable
            && stored.mailbox.has_older
            && match stored.mailbox.role {
                MailboxRole::Junk | MailboxRole::Trash => false,
                role => labels == (role == MailboxRole::All),
            }
    });
    stored.sort_by_key(|stored| stored.mailbox.role != MailboxRole::Inbox);
    stored
        .into_iter()
        .map(|stored| {
            let coverage = storage.archive_coverage(stored.mailbox.id)?;
            Ok((stored, coverage))
        })
        .collect::<Result<_, Error>>()
        .map(Some)
}

impl Engine {
    /// How far the account's old mail was looked through.
    pub(in crate::engine) fn attachment_archive(
        &self,
        account: AccountId,
    ) -> Result<ArchiveProgress, Error> {
        let storage = self.shared.lock()?;
        let Some(places) = places(&*storage, account)? else {
            return Ok(ArchiveProgress::default());
        };
        let mut progress = ArchiveProgress {
            state: ArchiveState::Complete,
            found: storage.archive_len(account)?,
            ..ArchiveProgress::default()
        };
        for (_, coverage) in places {
            let Some(coverage) = coverage else {
                progress.state = ArchiveState::Partial;
                continue;
            };
            if !coverage.complete {
                progress.state = ArchiveState::Partial;
            }
            progress.examined = progress.examined.saturating_add(coverage.examined);
            progress.missed = progress.missed.saturating_add(coverage.missed);
            progress.total = progress
                .total
                .saturating_add(coverage.total.unwrap_or(coverage.examined));
            progress.oldest = progress.oldest.into_iter().chain(coverage.oldest).min();
        }
        // Another batch might not fit. Asking for it again each time would
        // only read the same messages over.
        if progress.state == ArchiveState::Partial
            && progress.found.saturating_add(BATCH) > ARCHIVE_LIMIT
        {
            progress.state = ArchiveState::Full;
        }
        Ok(progress)
    }

    /// Stores the archived message and lists its files; `None` when its
    /// server has it no more.
    pub(in crate::engine) fn open_archived(
        &self,
        id: ArchivedId,
    ) -> Result<Option<AttachmentMatch>, Error> {
        let (account, mailbox, remote) = {
            let storage = self.shared.lock()?;
            let Some((mailbox, remote)) = storage.archived_place(id)? else {
                return Ok(None);
            };
            let account = storage
                .mailbox(mailbox)?
                .ok_or(Error::MailboxNotFound(mailbox))?
                .mailbox
                .account;
            (account, mailbox, remote)
        };
        let request = Request::OpenArchived { mailbox, remote };
        let (found, _) = self.shared.ask(account, request)?.hits()?;
        let Some(message) = found.into_iter().next() else {
            self.shared.lock()?.forget_archived(id)?;
            return Ok(None);
        };
        // The message is here either way, and can be opened.
        if let Err(error) = self.list_files(&message) {
            log::warn!("cannot list the files of an old message: {error}");
        }
        let filter = AttachmentFilter {
            account: Some(message.account),
            message: Some(message.id),
            dates: Some((message.date, message.date)),
            ..AttachmentFilter::default()
        };
        let listed = self
            .shared
            .lock()?
            .attachment_results(&filter, 0, 1)?
            .groups
            .into_iter()
            .find(|listed| listed.group.message.id == message.id);
        Ok(Some(listed.unwrap_or_else(|| AttachmentMatch {
            generation: 0,
            group: AttachmentGroup {
                message,
                attachments: Vec::new(),
            },
            matched: Vec::new(),
            retained: Vec::new(),
            sent: false,
        })))
    }

    /// Lists the files of one message now, downloading it when its server
    /// does not describe messages.
    fn list_files(&self, message: &MessageSummary) -> Result<(), Error> {
        let has_files = message.has_attachments == Some(true);
        if !matches!(
            self.list_local(message.id, has_files, None)?,
            Local::Missing
        ) {
            return Ok(());
        }
        let mut scan = Scan::default();
        let mut failed = Vec::new();
        match self.locate(0, message, true, &mut scan)? {
            Some(wanted) if wanted.described => self
                .list_remote(batches(vec![wanted]), &mut scan, &mut failed)
                .map(|_| ()),
            Some(wanted) => self.download(vec![wanted], &mut scan, &mut failed),
            None => Ok(()),
        }
    }

    /// Looks through one batch of the first mailbox that has more.
    pub(in crate::engine) fn scan_attachment_archive(
        &self,
        account: AccountId,
    ) -> Result<ArchiveProgress, Error> {
        let before = self.attachment_archive(account)?;
        if before.state != ArchiveState::Partial {
            return Ok(before);
        }
        let places = places(&*self.shared.lock()?, account)?.unwrap_or_default();
        let mut stopped = ArchiveState::Waiting;
        for (stored, coverage) in places {
            if coverage.is_some_and(|coverage| coverage.complete) {
                continue;
            }
            let request = Request::Archive {
                mailbox: stored.mailbox.id,
                count: BATCH,
            };
            match self.shared.ask(account, request)?.archived()? {
                Archived::Advanced | Archived::Complete => {
                    return self.attachment_archive(account);
                }
                Archived::Full => {
                    stopped = ArchiveState::Full;
                    break;
                }
                Archived::Waiting => {}
            }
        }
        Ok(ArchiveProgress {
            state: stopped,
            ..self.attachment_archive(account)?
        })
    }
}
