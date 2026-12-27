//! The changes queued for an account's server, as a person sees them: what
//! waits, and giving one up.

use fluxmail_proto::{OperationId, PendingOperation};

use super::Engine;
use crate::ops::{self, Op};
use crate::{Error, OpId};

impl Engine {
    /// Every account's queued changes that no server has accepted yet,
    /// account by account in the order they were added, each account's in
    /// the order they were queued.
    pub(super) fn pending_operations(&self) -> Result<Vec<PendingOperation>, Error> {
        let storage = self.shared.lock()?;
        let mut pending = Vec::new();
        for account in storage.accounts()? {
            pending.extend(ops::pending(&*storage, account.id)?);
        }
        Ok(pending)
    }

    /// Gives up a queued change that failed: the account's worker takes back
    /// what it did here the next time it replays the queue, instead of
    /// sending it. A change that is not queued (gone already, or given up
    /// before) is not found, and one that has not failed yet is still being
    /// sent and stays. A move to another account can be given up before
    /// that: it holds messages of an account that may work while its own
    /// cannot even log in, and then it is never attempted.
    pub(super) fn discard_operation(&self, id: OperationId) -> Result<(), Error> {
        let op = OpId(id.get());
        let mut storage = self.shared.lock()?;
        for account in storage.accounts()? {
            let Some(queued) = storage
                .queued_ops(account.id)?
                .into_iter()
                .find(|queued| queued.id == op)
            else {
                continue;
            };
            if queued.discarded {
                break;
            }
            let holds_originals = matches!(
                Op::decode(&queued),
                Some(Op::Append { sources, .. }) if !sources.is_empty()
            );
            if queued.attempts == 0 && !holds_originals {
                return Err(Error::OperationNotFailed(id));
            }
            storage.discard_op(op)?;
            ops::announce(&storage, account.id);
            // Still under the storage lock: a removal in between would
            // start a worker for a removed account.
            self.shared.push_flags(account.id);
            return Ok(());
        }
        Err(Error::OperationNotFound(id))
    }
}
