//! Inventory for account deletion. Preview and execution use the same
//! storage reads. No MIME, contact details, secrets or server calls.

use fluxmail_proto::{Account, AccountId, AccountRemovalImpact, Bytes, KeyId, OutboxState};
use sha2::{Digest, Sha256};

use crate::{
    CopyState, DkimSetup, Error, LocalRules, OutboxEntry, OutboxPhase, Storage, StorageError, ops,
};

pub(super) struct Assets {
    pub(super) account: Account,
    pub(super) private: Vec<KeyId>,
    pub(super) signing: Vec<DkimSetup>,
    pub(super) outbox: Vec<OutboxEntry>,
}

fn count(n: usize) -> Result<u64, StorageError> {
    u64::try_from(n).map_err(StorageError::backend)
}

impl Assets {
    pub(super) fn read(storage: &dyn Storage, id: AccountId) -> Result<Self, Error> {
        Ok(Self {
            account: storage.account(id)?.ok_or(Error::AccountNotFound(id))?,
            private: storage
                .keys()?
                .into_iter()
                .filter(|key| key.account == Some(id) && key.secret)
                .map(|key| key.id)
                .collect(),
            signing: storage.dkim_setups(id)?,
            outbox: storage.outbox(Some(id))?,
        })
    }

    pub(super) fn impact(&self, storage: &dyn Storage) -> Result<AccountRemovalImpact, Error> {
        let id = self.account.id;
        let (local, newest) = storage.account_removal_data(&self.account)?;
        let rules = storage.local_rules(id)?;
        let mut impact = AccountRemovalImpact {
            account: id,
            local,
            unsent: 0,
            server_held: 0,
            returned: 0,
            unconfirmed: 0,
            unfinished: 0,
            operations: count(ops::waiting(storage, id)?)?,
            private_keys: count(self.private.len())?,
            signing_keys: count(self.signing.len())?,
            local_rules: rules != LocalRules::default(),
            version: Bytes::default(),
        };
        // A different queued draft can replace the one reviewed while the
        // count stays the same. Bind the review to ids and checkpoints too.
        let mut version = Sha256::new();
        version.update(
            serde_json::to_vec(&(id, &self.account.address, newest, &self.private, rules))
                .map_err(StorageError::backend)?,
        );
        for setup in &self.signing {
            version.update(setup.identity.get().to_le_bytes());
            version.update(Sha256::digest(setup.record.as_bytes()));
        }
        for entry in &self.outbox {
            version.update(entry.item.id.get().to_le_bytes());
            version.update(serde_json::to_vec(&entry.phase).map_err(StorageError::backend)?);
            if entry.item.state == OutboxState::Returned {
                impact.returned += 1;
            } else if matches!(
                entry.phase,
                OutboxPhase::ServerHeld { .. } | OutboxPhase::ServerPending { .. }
            ) {
                impact.server_held += 1;
            } else if entry.item.accepted
                || entry.delivered
                || matches!(
                    entry.phase,
                    OutboxPhase::Filed(_) | OutboxPhase::FiledReplacing(_)
                )
            {
                impact.unfinished += 1;
            } else if entry.uncertain
                || entry.item.state == OutboxState::Working
                || matches!(
                    entry.phase,
                    OutboxPhase::Submitting
                        | OutboxPhase::HoldSubmitting { .. }
                        | OutboxPhase::Appending(_)
                        | OutboxPhase::Staged {
                            submitting: true,
                            ..
                        }
                )
                || entry
                    .copies
                    .iter()
                    .any(|copy| copy.state == CopyState::Submitting)
            {
                impact.unconfirmed += 1;
            } else {
                impact.unsent += 1;
            }
        }
        impact.version = Bytes(version.finalize().to_vec());
        Ok(impact)
    }
}

#[cfg(test)]
mod tests;
