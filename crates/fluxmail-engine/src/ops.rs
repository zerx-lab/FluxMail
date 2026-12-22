//! The operations the engine queues for an account's server.
//!
//! A change that reaches the server (a move, a copy, a deletion, a change
//! to the folder tree) is applied to storage at once, so the person sees
//! it, and queued ([`Storage::enqueue_op`]) so the account's driver sends it
//! when it can: the queue survives restarts and offline spells. A driver
//! replays the queue in order at the start of every sync round, before it
//! lists anything, so a listing never contradicts a change that has yet to
//! go out.
//!
//! Payloads name messages and mailboxes by the engine's ids plus the place
//! each message had on the server when the change was queued ([`Origin`]):
//! storage has moved it by the time the driver replays, and a driver cannot
//! ask where it was. A message that a queued operation still has to place
//! is *busy*: an exact inverse can cancel one unsent move, but other
//! structural changes wait until the server has caught up ([`busy`]), so
//! no operation ever names a place that only exists here.

use std::collections::HashSet;

use fluxmail_proto::{
    AccountId, Event, MailboxId, MailboxRole, MessageId, OperationId, OperationKind,
    PendingOperation,
};
use serde::{Deserialize, Serialize};

use crate::shared::Locked;
use crate::{
    Error, MessageLocation, OpId, OpKind, QueuedOp, RemoteError, RemoteErrorKind, Storage,
    StorageError, Uid,
};

/// Where a message was on its server when a change to it was queued, and
/// what it looked like then, so a refused change can be taken back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Origin {
    pub(crate) id: MessageId,
    pub(crate) mailbox: MailboxId,
    pub(crate) uid: Uid,
    pub(crate) remote_id: Option<String>,
    /// The folder's opaque server id, which can outlive its optimistic removal.
    #[serde(default)]
    pub(crate) mailbox_remote: Option<String>,
    /// The message was unread: moving it moves the mailboxes' unread counts.
    pub(crate) unread: bool,
    /// Its keywords as stored then.
    pub(crate) keywords: Vec<String>,
    /// Flags before the placement changed. Old queue entries only hold `unread`.
    #[serde(default)]
    pub(crate) flags: Option<fluxmail_proto::MessageFlags>,
}

impl Origin {
    /// The origin of message `id`, which lives at `location`.
    pub(crate) fn of(id: MessageId, location: &MessageLocation) -> Self {
        Self {
            id,
            mailbox: location.mailbox,
            uid: location.uid,
            remote_id: location.remote_id.clone(),
            mailbox_remote: location.remote_id.as_ref().map(|_| location.remote.clone()),
            unread: !location.flags.seen,
            keywords: location.keywords.clone(),
            flags: Some(location.flags),
        }
    }
}

/// The copy of a message moved to another account, with the original that
/// goes once the copy's server holds it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Sourced {
    pub(crate) copy: MessageId,
    pub(crate) source: MessageId,
}

/// The originals of those of `copies` that `sources` names.
pub(crate) fn sources_of(sources: &[Sourced], copies: &[MessageId]) -> Vec<MessageId> {
    sources
        .iter()
        .filter(|sourced| copies.contains(&sourced.copy))
        .map(|sourced| sourced.source)
        .collect()
}

/// A copy made here, with the message it was copied from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Copied {
    pub(crate) origin: Origin,
    /// The copy as stored: pending until the server has made it.
    pub(crate) copy: MessageId,
    #[serde(default)]
    pub(crate) phase: CopyPhase,
}

impl Copied {
    pub(crate) fn new(origin: Origin, copy: MessageId) -> Self {
        Self {
            origin,
            copy,
            phase: CopyPhase::Ready,
        }
    }
}

/// Only Graph's non-idempotent copy needs a durable send boundary.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum CopyPhase {
    #[default]
    Ready,
    Started,
    Uncertain,
}

/// A queued change, with what a driver needs to carry it out or take it
/// back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub(crate) enum Op {
    /// Move messages to a mailbox of their account, first adding and
    /// removing keywords at the origin (marking junk). All items are in one
    /// mailbox. Kind [`OpKind::Move`].
    Move {
        items: Vec<Origin>,
        to: MailboxId,
        add_keywords: Vec<String>,
        remove_keywords: Vec<String>,
        /// Each message of a new move can be taken back before replay
        /// claims it. Old payloads and retried moves may already have been
        /// sent.
        #[serde(default)]
        can_cancel: bool,
    },
    /// Copy messages to a mailbox of their account. Kind [`OpKind::Copy`].
    Copy { items: Vec<Copied>, to: MailboxId },
    /// Delete messages for good. Kind [`OpKind::Delete`].
    Delete { items: Vec<Origin> },
    /// Delete every message of a mailbox that the server held when the
    /// change was queued: those with a uid up to `up_to`. Kind
    /// [`OpKind::Expunge`].
    Expunge { mailbox: MailboxId, up_to: Uid },
    /// Empty an object-store mailbox. The first online attempt freezes the
    /// remote id set before any deletion. `known` holds messages cached at
    /// command time, including messages with a recent or skewed date.
    StoreExpunge {
        mailbox: MailboxId,
        known: Vec<String>,
        snapshot: Option<Vec<String>>,
    },
    /// Create the mailbox that storage already shows under a placeholder
    /// server name, named `name` under `parent`, as the special folder
    /// `role` when set (a JMAP server only). Kind [`OpKind::CreateMailbox`].
    CreateMailbox {
        mailbox: MailboxId,
        parent: Option<MailboxId>,
        name: String,
        #[serde(default)]
        role: Option<MailboxRole>,
    },
    /// Rename the mailbox, whose stored `path` is already the new one, to
    /// `name` under `parent`; `was` is what to restore when the server
    /// refuses. Kind [`OpKind::RenameMailbox`].
    RenameMailbox {
        mailbox: MailboxId,
        parent: Option<MailboxId>,
        name: String,
        was: Vec<String>,
    },
    /// Delete the mailbox the server knows as `remote`; storage has deleted
    /// it already. Kind [`OpKind::DeleteMailbox`].
    DeleteMailbox { remote: String },
    /// Store messages that were imported from a file, which storage already
    /// shows (pending) in `mailbox`, on the server. Each is taken off
    /// `items` once the server has it, so a retry sends only the rest. Kind
    /// [`OpKind::Append`].
    ///
    /// A copy of a message moved here from another account has its original
    /// in `sources`: the original goes once the server holds the copy, and
    /// stays when the server refuses it.
    Append {
        mailbox: MailboxId,
        items: Vec<MessageId>,
        #[serde(default)]
        sources: Vec<Sourced>,
    },
    /// Subscribe to, or unsubscribe from, a mailbox. Kind
    /// [`OpKind::Subscribe`].
    Subscribe {
        mailbox: MailboxId,
        subscribed: bool,
    },
    /// Mark read every message of a mailbox that the server held when the
    /// change was queued: those with a uid up to `up_to`. Kind
    /// [`OpKind::MarkRead`].
    MarkRead { mailbox: MailboxId, up_to: Uid },
    /// Mark read the unread messages of an object-store mailbox that the
    /// server received before the change was queued, and those of `known`:
    /// the ones that were unread here then, whatever date the server gave
    /// them. Kind [`OpKind::MarkRead`].
    StoreMarkRead {
        mailbox: MailboxId,
        known: Vec<String>,
    },
    /// Set a mailbox's color, or remove it (`None`); `was` is what to
    /// restore when the server refuses. IMAP keeps it as a mailbox
    /// annotation (METADATA), Gmail as the label's color. Kind
    /// [`OpKind::SetMailboxColor`].
    SetColor {
        mailbox: MailboxId,
        color: Option<fluxmail_proto::MailboxColor>,
        was: Option<fluxmail_proto::MailboxColor>,
    },
}

impl Op {
    pub(crate) fn kind(&self) -> OpKind {
        match self {
            Self::Move { .. } => OpKind::Move,
            Self::Copy { .. } => OpKind::Copy,
            Self::Append { .. } => OpKind::Append,
            Self::Delete { .. } => OpKind::Delete,
            Self::Expunge { .. } | Self::StoreExpunge { .. } => OpKind::Expunge,
            Self::CreateMailbox { .. } => OpKind::CreateMailbox,
            Self::RenameMailbox { .. } => OpKind::RenameMailbox,
            Self::DeleteMailbox { .. } => OpKind::DeleteMailbox,
            Self::Subscribe { .. } => OpKind::Subscribe,
            Self::MarkRead { .. } | Self::StoreMarkRead { .. } => OpKind::MarkRead,
            Self::SetColor { .. } => OpKind::SetMailboxColor,
        }
    }

    /// Appends the operation to the account's queue and tells subscribers.
    pub(crate) fn enqueue(
        &self,
        storage: &mut Locked<'_>,
        account: AccountId,
        now: i64,
    ) -> Result<QueuedOp, Error> {
        let payload = serde_json::to_vec(self).map_err(StorageError::backend)?;
        let queued = storage.enqueue_op(account, self.kind(), payload, now)?;
        announce(storage, account);
        Ok(queued)
    }

    /// What `queued`, which holds this operation, shows of it to people.
    fn describe(
        &self,
        queued: &QueuedOp,
        storage: &dyn Storage,
    ) -> Result<PendingOperation, Error> {
        let (kind, messages, mailbox) = match self {
            Self::Move { items, to, .. } => (
                OperationKind::MoveMessages,
                items.iter().map(|origin| origin.id).collect(),
                Some(*to),
            ),
            Self::Copy { items, to } => (
                OperationKind::CopyMessages,
                items.iter().map(|copied| copied.origin.id).collect(),
                Some(*to),
            ),
            Self::Delete { items } => (
                OperationKind::DeleteMessages,
                items.iter().map(|origin| origin.id).collect(),
                None,
            ),
            Self::Append { mailbox, items, .. } => {
                (OperationKind::ImportMessages, items.clone(), Some(*mailbox))
            }
            Self::Expunge { mailbox, .. } | Self::StoreExpunge { mailbox, .. } => {
                (OperationKind::EmptyMailbox, Vec::new(), Some(*mailbox))
            }
            Self::CreateMailbox { mailbox, .. } => {
                (OperationKind::CreateMailbox, Vec::new(), Some(*mailbox))
            }
            Self::RenameMailbox { mailbox, .. } => {
                (OperationKind::RenameMailbox, Vec::new(), Some(*mailbox))
            }
            Self::DeleteMailbox { .. } => (OperationKind::DeleteMailbox, Vec::new(), None),
            Self::Subscribe { mailbox, .. } => {
                (OperationKind::SetSubscribed, Vec::new(), Some(*mailbox))
            }
            Self::MarkRead { mailbox, .. } | Self::StoreMarkRead { mailbox, .. } => {
                (OperationKind::MarkMailboxRead, Vec::new(), Some(*mailbox))
            }
            Self::SetColor { mailbox, .. } => {
                (OperationKind::SetMailboxColor, Vec::new(), Some(*mailbox))
            }
        };
        let mailbox = match mailbox {
            Some(id) if storage.mailbox(id)?.is_some() => Some(id),
            _ => None,
        };
        Ok(PendingOperation {
            id: OperationId::new(queued.id.0),
            account: queued.account,
            kind,
            messages,
            mailbox,
            attempts: queued.attempts,
            failure: queued.failure.clone(),
        })
    }

    /// Checkpoints progress without moving this operation behind later ones.
    pub(crate) fn checkpoint(&self, storage: &mut dyn Storage, id: OpId) -> Result<(), Error> {
        let payload = serde_json::to_vec(self).map_err(StorageError::backend)?;
        if !storage.replace_op_payload(id, payload)? {
            return Err(Error::SyncStopped);
        }
        Ok(())
    }

    /// Claims a cancellable move before doing anything with it: closes the
    /// undo window durably, and takes over what an undo left of the entry
    /// since the worker listed the queue. `false` when it left nothing.
    pub(crate) fn claim_move(
        &mut self,
        storage: &mut dyn Storage,
        queued: &QueuedOp,
    ) -> Result<bool, Error> {
        if !matches!(
            self,
            Self::Move {
                can_cancel: true,
                ..
            }
        ) {
            return Ok(true);
        }
        let current = storage
            .queued_ops(queued.account)?
            .into_iter()
            .find(|entry| entry.id == queued.id);
        let Some(mut op) = current.as_ref().and_then(Self::decode) else {
            return Ok(false);
        };
        if let Self::Move { can_cancel, .. } = &mut op {
            *can_cancel = false;
        }
        *self = op;
        let payload = serde_json::to_vec(self).map_err(StorageError::backend)?;
        Ok(storage.replace_op_payload(queued.id, payload)?)
    }

    /// The operation a queue entry holds; `None` for one this engine cannot
    /// read (written by another version, or of a kind no driver queues).
    pub(crate) fn decode(queued: &QueuedOp) -> Option<Self> {
        match serde_json::from_slice(&queued.payload) {
            Ok(op) => Some(op),
            Err(error) => {
                log::warn!(
                    "dropping queued operation {}: its payload is unreadable: {error}",
                    queued.id.0
                );
                None
            }
        }
    }

    /// The messages this operation still has to place on the server.
    fn places(&self) -> Vec<MessageId> {
        match self {
            Self::Move { items, .. } | Self::Delete { items } => {
                items.iter().map(|origin| origin.id).collect()
            }
            Self::Copy { items, .. } => items
                .iter()
                .filter(|copied| copied.phase != CopyPhase::Uncertain)
                .flat_map(|copied| [copied.origin.id, copied.copy])
                .collect(),
            Self::Append { items, .. } => items.clone(),
            _ => Vec::new(),
        }
    }

    /// Whether the operation depends on `mailbox` as a place that a
    /// message or a folder goes to or hangs under: one that cannot be
    /// carried out once the mailbox was never made.
    pub(crate) fn needs(&self, mailbox: MailboxId) -> bool {
        match self {
            Self::Move { to, .. } | Self::Copy { to, .. } => *to == mailbox,
            Self::Append {
                mailbox: target, ..
            } => *target == mailbox,
            Self::CreateMailbox { parent, .. } => *parent == Some(mailbox),
            Self::RenameMailbox {
                mailbox: renamed,
                parent,
                ..
            } => *renamed == mailbox || *parent == Some(mailbox),
            Self::Subscribe {
                mailbox: subscribed,
                ..
            } => *subscribed == mailbox,
            Self::SetColor {
                mailbox: colored, ..
            } => *colored == mailbox,
            Self::Delete { .. }
            | Self::Expunge { .. }
            | Self::StoreExpunge { .. }
            | Self::DeleteMailbox { .. }
            | Self::MarkRead { .. }
            | Self::StoreMarkRead { .. } => false,
        }
    }
}

/// The account's queued operations in order, each with what it decodes to;
/// an entry that does not decode is finished here, since nothing could ever
/// carry it out.
pub(crate) fn queued(
    storage: &mut dyn Storage,
    account: AccountId,
) -> Result<Vec<(QueuedOp, Op)>, Error> {
    let mut ops = Vec::new();
    for queued in storage.queued_ops(account)? {
        match Op::decode(&queued) {
            Some(op) => ops.push((queued, op)),
            None => {
                storage.finish_op(queued.id)?;
            }
        }
    }
    Ok(ops)
}

/// The account's messages that a queued operation has yet to place on the
/// server.
pub(crate) fn busy(storage: &dyn Storage, account: AccountId) -> Result<HashSet<MessageId>, Error> {
    busy_except(storage, account, None)
}

pub(crate) fn busy_except(
    storage: &dyn Storage,
    account: AccountId,
    except: Option<OpId>,
) -> Result<HashSet<MessageId>, Error> {
    Ok(storage
        .queued_ops(account)?
        .iter()
        .filter(|entry| Some(entry.id) != except)
        .filter_map(Op::decode)
        .flat_map(|op| op.places())
        .collect())
}

/// The messages, of any account, that are moving to another account: their
/// copy waits in a queue for its server, and the original goes once the
/// server holds it. Until then no structural change to the original is
/// accepted.
pub(crate) fn in_flight(storage: &dyn Storage) -> Result<HashSet<MessageId>, Error> {
    let mut sources = HashSet::new();
    for account in storage.accounts()? {
        for queued in storage.queued_ops(account.id)? {
            if let Some(Op::Append {
                sources: moving, ..
            }) = Op::decode(&queued)
            {
                sources.extend(moving.into_iter().map(|sourced| sourced.source));
            }
        }
    }
    Ok(sources)
}

/// The server name of a mailbox made here, until its server has created it.
/// No server lists a name that starts with a control character, so a
/// placeholder never collides with a real mailbox.
const PLACEHOLDER: &str = "\u{1}new:";

/// The placeholder server name for a mailbox made here at `path`.
pub(crate) fn placeholder_remote(path: &[String]) -> String {
    format!("{PLACEHOLDER}{}", path.join("/"))
}

/// Whether `remote` is a placeholder: its server has not created the
/// mailbox yet.
pub(crate) fn is_placeholder(remote: &str) -> bool {
    remote.starts_with(PLACEHOLDER)
}

/// Refuses a message over the server's size limit before any of it is sent,
/// as the server would: the message is not retried, it is taken back.
pub(crate) fn within_upload_limit(raw: &[u8], limit: Option<u64>) -> Result<(), RemoteError> {
    let size = u64::try_from(raw.len()).unwrap_or(u64::MAX);
    match limit {
        Some(limit) if size > limit => Err(RemoteError::new(
            RemoteErrorKind::Protocol,
            Error::TooLarge { size, limit }.to_string(),
        )),
        _ => Ok(()),
    }
}

/// A number of messages as the signed count [`shift_counts`] takes.
pub(crate) fn count(messages: usize) -> i64 {
    i64::try_from(messages).unwrap_or(i64::MAX)
}

/// How many messages `origins` name, and how many of them were unread.
pub(crate) fn tally(origins: &[Origin]) -> (i64, i64) {
    (
        count(origins.len()),
        count(origins.iter().filter(|origin| origin.unread).count()),
    )
}

/// Tells subscribers the account's queued operations as they stand now. A
/// notice that cannot be made is logged: the queue itself is intact.
pub(crate) fn announce(storage: &Locked<'_>, account: AccountId) {
    match pending(&**storage, account) {
        Ok(operations) => storage.publish(Event::PendingOperationsChanged {
            account,
            operations,
        }),
        Err(error) => {
            log::warn!("account {account}: cannot list the queued operations: {error}");
        }
    }
}

/// What the account's queue holds that its server has not accepted: the
/// operations in the order they were queued, without those given up.
pub(crate) fn pending(
    storage: &dyn Storage,
    account: AccountId,
) -> Result<Vec<PendingOperation>, Error> {
    let mut pending = Vec::new();
    for queued in storage.queued_ops(account)? {
        if queued.discarded {
            continue;
        }
        let Some(op) = Op::decode(&queued) else {
            continue;
        };
        pending.push(op.describe(&queued, storage)?);
    }
    Ok(pending)
}

/// Leaves `op` of a queued operation, in its place in the queue.
pub(crate) fn shorten(storage: &mut Locked<'_>, queued: &QueuedOp, op: &Op) -> Result<(), Error> {
    op.checkpoint(&mut **storage, queued.id)?;
    announce(storage, queued.account);
    Ok(())
}

/// Removes an operation the driver has carried out (or taken back) from the
/// queue.
pub(crate) fn finish(storage: &mut Locked<'_>, queued: &QueuedOp) -> Result<(), Error> {
    storage.finish_op(queued.id)?;
    announce(storage, queued.account);
    Ok(())
}

/// Records why an attempt at an operation failed, on the entry that stays.
pub(crate) fn fail(
    storage: &mut Locked<'_>,
    queued: &QueuedOp,
    failure: &str,
) -> Result<(), Error> {
    storage.fail_op(queued.id, failure)?;
    announce(storage, queued.account);
    Ok(())
}

/// Moves the mailbox's counts by `total` and `unread` messages (negative to
/// lower them), never below zero or the unread count above the total.
/// `Ok(false)` when they did not change or the mailbox is gone.
pub(crate) fn shift_counts(
    storage: &mut dyn Storage,
    mailbox: MailboxId,
    total: i64,
    unread: i64,
) -> Result<bool, Error> {
    let Some(stored) = storage.mailbox(mailbox)? else {
        return Ok(false);
    };
    let total = shifted(stored.mailbox.total, total);
    let unread = shifted(stored.mailbox.unread, unread).min(total);
    Ok(storage.set_mailbox_counts(mailbox, total, unread)?)
}

fn shifted(count: u32, by: i64) -> u32 {
    u32::try_from(i64::from(count).saturating_add(by).max(0)).unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn origin(id: i64) -> Origin {
        Origin {
            id: MessageId::new(id),
            mailbox: MailboxId::new(1),
            uid: 10,
            remote_id: None,
            mailbox_remote: None,
            unread: true,
            keywords: vec!["work".to_owned()],
            flags: None,
        }
    }

    #[test]
    fn every_operation_survives_its_payload() {
        let ops = [
            Op::Move {
                items: vec![origin(1)],
                to: MailboxId::new(2),
                add_keywords: vec!["$Junk".to_owned()],
                remove_keywords: Vec::new(),
                can_cancel: true,
            },
            Op::Copy {
                items: vec![Copied::new(origin(1), MessageId::new(9))],
                to: MailboxId::new(2),
            },
            Op::Delete {
                items: vec![origin(3)],
            },
            Op::Expunge {
                mailbox: MailboxId::new(4),
                up_to: 77,
            },
            Op::CreateMailbox {
                mailbox: MailboxId::new(5),
                parent: Some(MailboxId::new(4)),
                name: "Receipts".to_owned(),
                role: Some(MailboxRole::Archive),
            },
            Op::RenameMailbox {
                mailbox: MailboxId::new(5),
                parent: None,
                name: "Bills".to_owned(),
                was: vec!["Receipts".to_owned()],
            },
            Op::DeleteMailbox {
                remote: "Old".to_owned(),
            },
            Op::Subscribe {
                mailbox: MailboxId::new(5),
                subscribed: false,
            },
        ];
        for op in ops {
            let payload = serde_json::to_vec(&op).unwrap();
            let queued = QueuedOp {
                id: crate::OpId(1),
                account: AccountId::new(1),
                kind: op.kind(),
                payload,
                queued_at: 0,
                attempts: 0,
                failure: None,
                discarded: false,
            };
            assert_eq!(Op::decode(&queued), Some(op));
        }
    }

    #[test]
    fn a_payload_nobody_can_read_decodes_to_nothing() {
        let queued = QueuedOp {
            id: crate::OpId(1),
            account: AccountId::new(1),
            kind: OpKind::Append,
            payload: b"{\"op\":\"teleport\"}".to_vec(),
            queued_at: 0,
            attempts: 0,
            failure: None,
            discarded: false,
        };
        assert_eq!(Op::decode(&queued), None);
    }

    #[test]
    fn a_copy_busies_the_source_and_the_copy_alike() {
        let op = Op::Copy {
            items: vec![Copied::new(origin(1), MessageId::new(9))],
            to: MailboxId::new(2),
        };
        assert_eq!(op.places(), [MessageId::new(1), MessageId::new(9)]);
        assert!(
            Op::Subscribe {
                mailbox: MailboxId::new(1),
                subscribed: true
            }
            .places()
            .is_empty()
        );
    }
}
