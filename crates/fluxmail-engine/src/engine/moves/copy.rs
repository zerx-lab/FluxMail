//! Copying messages within one account, from a command and from the rules
//! the engine runs itself.

use std::collections::{BTreeMap, HashMap};

use fluxmail_proto::{AccountId, Event, MailboxId, MessageId, MessageSummary};

use super::{target_account, vet};
use crate::Error;
use crate::driver::Placement;
use crate::engine::place::{Placed, announce_mailboxes, placement_of};
use crate::ops::{self, Copied, Op, Origin};
use crate::shared::{Locked, Shared};

/// Copies `placed`, which all live in the account of mailbox `to`, into
/// `to`, here and on the server through queued operations unless the account
/// keeps its folders on this device only. Messages already in `to` are left
/// alone. `push` asks the account's worker to send the change to its server,
/// still under the storage lock.
pub(in crate::engine) fn copy_with(
    shared: &Shared,
    push: &dyn Fn(AccountId),
    storage: &mut Locked<'_>,
    placed: Vec<Placed>,
    to: MailboxId,
) -> Result<(), Error> {
    let account = target_account(&**storage, to)?;
    let copying: Vec<Placed> = placed
        .into_iter()
        .filter(|message| message.location.mailbox != to)
        .collect();
    if copying.is_empty() {
        return Ok(());
    }
    vet(&**storage, copying.iter(), to, false)?;
    let placement = placement_of(&**storage, account)?;
    let origins: HashMap<MessageId, Origin> = copying
        .iter()
        .map(|message| (message.id, Origin::of(message.id, &message.location)))
        .collect();
    let ids: Vec<MessageId> = copying.iter().map(|message| message.id).collect();
    let copies = storage.copy_messages(&ids, to, placement == Placement::Pending)?;
    if placement != Placement::Local {
        let queued = queue_copies(shared, storage, account, to, &copies, &origins);
        if let Err(error) = queued {
            // The server never hears of these: forget the copies.
            let made: Vec<MessageId> = copies.iter().map(|(_, copy)| copy.id).collect();
            if let Err(undo) = storage.delete_messages(&made) {
                log::warn!("cannot take back the copies of a refused copy: {undo}");
            }
            return Err(error);
        }
    }
    let unread = copies.iter().filter(|(_, copy)| !copy.flags.seen).count();
    ops::shift_counts(
        &mut **storage,
        to,
        ops::count(copies.len()),
        ops::count(unread),
    )?;
    let made = copies.into_iter().map(|(_, copy)| copy).collect::<Vec<_>>();
    if !made.is_empty() {
        storage.publish(Event::MessagesUpserted(made));
    }
    announce_mailboxes(storage, account)?;
    if placement != Placement::Local {
        push(account);
    }
    Ok(())
}

/// Queues one copy operation per mailbox the originals are in.
fn queue_copies(
    shared: &Shared,
    storage: &mut Locked<'_>,
    account: AccountId,
    to: MailboxId,
    copies: &[(MessageId, MessageSummary)],
    origins: &HashMap<MessageId, Origin>,
) -> Result<(), Error> {
    let mut groups: BTreeMap<MailboxId, Vec<Copied>> = BTreeMap::new();
    for (source, copy) in copies {
        let Some(origin) = origins.get(source) else {
            continue;
        };
        groups
            .entry(origin.mailbox)
            .or_default()
            .push(Copied::new(origin.clone(), copy.id));
    }
    let now = shared.clock.now();
    for (_, items) in groups {
        Op::Copy { items, to }.enqueue(storage, account, now)?;
    }
    Ok(())
}
