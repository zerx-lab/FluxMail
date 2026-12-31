//! Retrying an interrupted import of mail without Message-IDs. The same
//! file may intentionally contain byte-identical messages. Never scan the
//! mailbox looking for matches: one source position can check only the
//! single local copy reported for it by a previous attempt.

use std::collections::{BTreeMap, HashSet};

use fluxmail_proto::{
    AccountId, Bytes, ImportCheck, ImportReport, MAX_IMPORT_CHECKS, MailImportSource, MailboxId,
    MessageId,
};

use super::{Engine, Prepared, Tally, own_id};
use crate::{Error, Storage};

#[derive(Default)]
pub(super) struct Resume {
    next: u64,
    checks: BTreeMap<u32, ImportCheck>,
    retrying: bool,
}

impl Engine {
    pub(in crate::engine) fn import_from(
        &self,
        request: Option<Bytes>,
        source: MailImportSource,
        checks: Vec<ImportCheck>,
    ) -> Result<(), Error> {
        if request
            .as_ref()
            .is_some_and(|id| id.len() != ImportReport::REQUEST_BYTES)
        {
            return Err(Error::InvalidTransfer(
                "invalid import request id".to_owned(),
            ));
        }
        let resume = if request.is_some() && checks.is_empty() {
            Resume::default()
        } else {
            Resume::retry(checks)?
        };
        let tally = Tally {
            request,
            resume,
            ..Default::default()
        };
        match source {
            MailImportSource::Reviewed {
                destination,
                messages,
            } => self.import_reviewed(destination, messages, tally),
            MailImportSource::File {
                mailbox,
                format,
                data,
            } => self.import_file_with(mailbox, format, &data, tally),
            MailImportSource::Maildir { mailbox, path } => {
                self.import_maildir_with(mailbox, &path, tally)
            }
            MailImportSource::MaildirTree { account, path } => {
                self.import_maildir_tree_with(account, &path, None, tally)
            }
            MailImportSource::Pop3MaildirTree {
                account,
                path,
                inbox,
            } => self.import_maildir_tree_with(account, &path, Some(inbox), tally),
        }
    }
}

impl Resume {
    fn retry(checks: Vec<ImportCheck>) -> Result<Self, Error> {
        if !(1..=MAX_IMPORT_CHECKS).contains(&checks.len()) {
            return Err(Error::InvalidTransfer(
                "invalid number of retry checks".to_owned(),
            ));
        }
        let mut seen = HashSet::new();
        let mut positions = BTreeMap::new();
        for check in checks {
            if !seen.insert(check.message) || positions.insert(check.position, check).is_some() {
                return Err(Error::InvalidTransfer("repeated retry check".to_owned()));
            }
        }
        Ok(Self {
            checks: positions,
            retrying: true,
            next: 0,
        })
    }

    pub(super) fn number(&mut self, prepared: &mut Prepared) {
        if own_id(prepared).is_none() {
            prepared.position = u32::try_from(self.next).ok();
        }
        self.next = self.next.saturating_add(1);
    }

    /// Called with the storage lock held immediately before insertion.
    /// Missing, changed, moved or unavailable copies do not prove a match.
    pub(super) fn drop_confirmed(
        &self,
        storage: &dyn Storage,
        account: AccountId,
        mailbox: MailboxId,
        chunk: &mut Vec<Prepared>,
    ) -> Result<(), Error> {
        if !self.retrying {
            return Ok(());
        }
        let mut kept = Vec::with_capacity(chunk.len());
        for prepared in std::mem::take(chunk) {
            if let Some(check) = prepared.position.and_then(|index| self.checks.get(&index))
                && check.mailbox == mailbox
                && let Some(raw) = prepared.message.raw.as_deref()
                && storage
                    .message_location(check.message)?
                    .is_some_and(|location| {
                        location.account == account && location.mailbox == mailbox
                    })
                && storage
                    .message_links(check.message)?
                    .is_some_and(|links| links.message_id.as_deref().is_none_or(str::is_empty))
                && storage.body_len(check.message)? == Some(u64::from(prepared.message.size))
                && storage.message_body(check.message)?.as_deref() == Some(raw)
            {
                continue;
            }
            kept.push(prepared);
        }
        *chunk = kept;
        Ok(())
    }

    pub(super) fn remember(&mut self, position: u32, mailbox: MailboxId, message: MessageId) {
        if self.checks.len() < MAX_IMPORT_CHECKS || self.checks.contains_key(&position) {
            self.checks.insert(
                position,
                ImportCheck {
                    position,
                    mailbox,
                    message,
                },
            );
        }
    }

    /// Preserve unreached positions if a retry fails earlier than the
    /// previous attempt. A completed import never leaves retry state.
    pub(super) fn for_report(self, failed: bool) -> Vec<ImportCheck> {
        if failed {
            self.checks.into_values().collect()
        } else {
            Vec::new()
        }
    }
}
