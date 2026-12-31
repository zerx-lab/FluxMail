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

use std::collections::{BTreeMap, HashMap, HashSet};

use fluxmail_proto::{
    AccountId, Event, MailboxId, MailboxRole, MessageFlags, MessageId, OperationId, OperationKind,
    PendingOperation,
};
use serde::{Deserialize, Deserializer, Serialize};

use crate::driver::folders_are_labels;
use crate::shared::Locked;
use crate::{
    DirtyMessage, Error, MailboxRecord, MessageLocation, NewMessage, NewOp, OpId, OpKind, QueuedOp,
    RemoteError, RemoteErrorKind, Storage, StorageError, StoredMailbox, Uid,
};

/// Where a message was on its server when a change to it was queued, and
/// what it looked like then, so a refused change can be taken back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Origin {
    pub(crate) id: MessageId,
    pub(crate) mailbox: MailboxId,
    pub(crate) uid: Uid,
    /// The UIDVALIDITY `uid` belongs to: after the server renumbered the
    /// mailbox, the uid names another message. Old queue entries lack it.
    #[serde(default)]
    pub(crate) uid_validity: Option<u32>,
    pub(crate) remote_id: Option<String>,
    /// The folder's opaque server id, which can outlive its optimistic removal.
    #[serde(default)]
    pub(crate) mailbox_remote: Option<String>,
    /// The message was unread: moving it moves the mailboxes' unread counts.
    pub(crate) unread: bool,
    /// It was unread on the server, which may have yet to hear that it was
    /// marked here. Old queue entries lack it.
    #[serde(default)]
    pub(crate) unread_there: Option<bool>,
    /// Its keywords as stored then.
    pub(crate) keywords: Vec<String>,
    /// Flags before the placement changed. Old queue entries only hold `unread`.
    #[serde(default)]
    pub(crate) flags: Option<fluxmail_proto::MessageFlags>,
    /// When it had reached the mailbox, `Some(None)` when that was not
    /// known. Old queue entries lack it.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub(crate) saved: Option<Option<i64>>,
}

/// Reads a field that is there, so that its `null` differs from its absence.
fn present<'de, D: Deserializer<'de>>(field: D) -> Result<Option<Option<i64>>, D::Error> {
    Option::deserialize(field).map(Some)
}

impl Origin {
    /// The origin of message `id`, which lives at `location`.
    pub(crate) fn of(id: MessageId, location: &MessageLocation) -> Self {
        Self {
            id,
            mailbox: location.mailbox,
            uid: location.uid,
            uid_validity: location.uid_validity,
            remote_id: location.remote_id.clone(),
            mailbox_remote: location.remote_id.as_ref().map(|_| location.remote.clone()),
            unread: !location.flags.seen,
            unread_there: (!location.edits.unsure)
                .then_some(location.flags.seen == location.edits.flags.seen),
            keywords: location.keywords.clone(),
            flags: Some(location.flags),
            saved: Some(location.saved),
        }
    }

    /// The uid to put the message back under: the one its server gave it.
    /// `None` in an object store, whose uids are storage's own: another
    /// message may have got the old one since.
    pub(crate) fn uid_to_restore(&self) -> Option<Uid> {
        self.remote_id.is_none().then_some(self.uid)
    }

    /// Whether the server counts the message as unread.
    fn counts_unread(&self) -> bool {
        self.unread_there.unwrap_or(self.unread)
    }

    /// Whether `other` names the same message at the same place.
    fn same_place(&self, other: &Self) -> bool {
        self.mailbox == other.mailbox
            && match (&self.remote_id, &other.remote_id) {
                (None, None) => self.uid == other.uid && self.uid_validity == other.uid_validity,
                (own, other) => own == other,
            }
    }
}

/// Whether uids queued under the UIDVALIDITY `recorded` still name the same
/// messages in a mailbox stored with `stored`. An entry of an older version
/// has none recorded and is taken to: what it does to the server is checked
/// when it is carried out.
pub(crate) fn current(recorded: Option<u32>, stored: Option<u32>) -> bool {
    recorded.is_none() || recorded == stored
}

/// The highest uid the server is known to have given in the mailbox
/// `stored`, with the UIDVALIDITY it belongs to: that of the newest message
/// stored, or the one before what the last status said comes next. `None`
/// when nothing is known of its numbering.
pub(crate) fn numbered(
    storage: &dyn Storage,
    stored: &StoredMailbox,
) -> Result<Option<(u32, Uid)>, Error> {
    let status = stored.status.as_ref();
    let Some(uid_validity) = stored
        .uid_validity
        .or(status.map(|status| status.uid_validity))
    else {
        return Ok(None);
    };
    let newest = if stored.uid_validity.is_some() {
        storage
            .newest_refs(stored.mailbox.id, 1)?
            .first()
            .map(|message| message.uid)
    } else {
        // Never synced: what is stored there has no uid of the server yet.
        None
    };
    let announced = status
        .filter(|status| status.uid_validity == uid_validity)
        .and_then(|status| status.uid_next)
        .map(|next| next.saturating_sub(1));
    Ok(newest
        .max(announced)
        .filter(|&uid| uid > 0)
        .map(|uid| (uid_validity, uid)))
}

/// What tells a message from the others of a mailbox while the uid the
/// server gave it there is not known.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Fingerprint {
    message_id: Option<String>,
    size: u32,
    date: i64,
    subject: String,
}

/// What a message is told by: its `Message-ID` and size, or the rest of its
/// envelope when it has no `Message-ID`. The id alone does not do: what one
/// sends to oneself and a mailing list's copy share it.
type Identity<'a> = (Option<&'a str>, u32, Option<(i64, &'a str)>);

fn identity<'a>(
    message_id: Option<&'a str>,
    size: u32,
    date: i64,
    subject: &'a str,
) -> Identity<'a> {
    let rest = message_id.is_none().then_some((date, subject));
    (message_id, size, rest)
}

fn identity_of(message: &NewMessage) -> Identity<'_> {
    identity(
        message.links.message_id.as_deref(),
        message.size,
        message.date,
        &message.subject,
    )
}

impl Fingerprint {
    /// That of the stored message `id`; `None` when it is gone.
    pub(crate) fn of(storage: &dyn Storage, id: MessageId) -> Result<Option<Self>, StorageError> {
        let (Some(summary), Some(links)) = (
            storage.summaries(&[id])?.into_iter().next(),
            storage.message_links(id)?,
        ) else {
            return Ok(None);
        };
        Ok(Some(Self {
            message_id: links.message_id,
            size: summary.size,
            date: summary.date,
            subject: summary.subject,
        }))
    }

    fn identity(&self) -> Identity<'_> {
        identity(
            self.message_id.as_deref(),
            self.size,
            self.date,
            &self.subject,
        )
    }

    pub(crate) fn message_id(&self) -> Option<&str> {
        self.message_id.as_deref()
    }

    /// Whether `candidate`, on the server, can be the message.
    pub(crate) fn matches(&self, candidate: &NewMessage) -> bool {
        self.identity() == identity_of(candidate)
    }
}

/// The uids of those of `candidates` that are the messages `wanted`. Each of
/// these is one message: where more candidates match than are wanted, nothing
/// tells which are meant, and none of them is returned.
pub(crate) fn told_apart(wanted: &[Fingerprint], candidates: &[NewMessage]) -> HashSet<Uid> {
    let mut counts: HashMap<Identity<'_>, usize> = HashMap::new();
    for own in wanted {
        *counts.entry(own.identity()).or_default() += 1;
    }
    let mut found: HashMap<Identity<'_>, Vec<Uid>> = HashMap::new();
    for candidate in candidates {
        let identity = identity_of(candidate);
        if counts.contains_key(&identity) {
            found.entry(identity).or_default().push(candidate.uid);
        }
    }
    found
        .into_iter()
        .filter(|(identity, uids)| counts.get(identity).is_some_and(|&most| uids.len() <= most))
        .flat_map(|(_, uids)| uids)
        .collect()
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
        /// Nobody asked for the move: the engine files mail of blocked
        /// senders with it, and tries again by itself. That the server
        /// refused it is logged and not told to the person.
        #[serde(default)]
        quiet: bool,
    },
    /// Copy messages to a mailbox of their account. Kind [`OpKind::Copy`].
    Copy { items: Vec<Copied>, to: MailboxId },
    /// Delete messages for good. Kind [`OpKind::Delete`].
    Delete { items: Vec<Origin> },
    /// Delete every message of a mailbox that the server held when the
    /// change was queued: those with a uid up to `up_to`, and those of
    /// `arriving`, which earlier operations were still to put there and
    /// whose uids nobody knew. Those of `keep` stay: they were to leave the
    /// mailbox first and are still in it (see [`spare`]). `up_to` and `keep`
    /// are uids of `uid_validity`; without one, nothing says what they name.
    /// Kind [`OpKind::Expunge`].
    Expunge {
        mailbox: MailboxId,
        up_to: Uid,
        #[serde(default)]
        uid_validity: Option<u32>,
        #[serde(default)]
        arriving: Vec<Fingerprint>,
        #[serde(default)]
        keep: Vec<Uid>,
    },
    /// Empty an object-store mailbox. The first online attempt freezes the
    /// remote id set before any deletion. `known` holds messages cached at
    /// command time, including messages with a recent or skewed date. Those
    /// of `keep` stay, as for [`Op::Expunge`].
    StoreExpunge {
        mailbox: MailboxId,
        known: Vec<String>,
        snapshot: Option<Vec<String>>,
        #[serde(default)]
        keep: Vec<String>,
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
    /// refuses. `left` are the folders this takes it out of (see
    /// [`folders_above`]): it is still in them when the server refuses, so
    /// they must not be deleted then. `uid_validity` tells the mailbox from
    /// another one that got its name before the rename went out: a sync in
    /// between stores that of the new one. Payloads of older versions hold
    /// neither. Kind [`OpKind::RenameMailbox`].
    RenameMailbox {
        mailbox: MailboxId,
        parent: Option<MailboxId>,
        name: String,
        was: Vec<String>,
        #[serde(default)]
        left: Option<Vec<MailboxId>>,
        #[serde(default)]
        uid_validity: Option<u32>,
    },
    /// Delete the mailbox the server knows as `remote`; storage has deleted
    /// it already. Operations queued before it still name it by `mailbox`,
    /// its id then: they find its server name and UIDVALIDITY here (see
    /// [`deletion_of`]). `above` are the folders it was in when it was
    /// deleted: a server may delete it along with any of them (see
    /// [`folders_above`]). `container` says that it could hold no mail then,
    /// so one that can by now is another one. Payloads of older versions
    /// hold none of these. Kind [`OpKind::DeleteMailbox`].
    DeleteMailbox {
        remote: String,
        #[serde(default)]
        mailbox: Option<MailboxId>,
        #[serde(default)]
        uid_validity: Option<u32>,
        #[serde(default)]
        above: Option<Vec<MailboxId>>,
        #[serde(default)]
        container: bool,
    },
    /// Store messages that were imported from a file, which storage already
    /// shows (pending) in `mailbox`, on the server. Each is taken off
    /// `items` once the server has it, so a retry sends only the rest. Kind
    /// [`OpKind::Append`].
    ///
    /// A copy of a message moved here from another account has its original
    /// in `sources`: the original goes once the server holds the copy, and
    /// stays when the server refuses it.
    ///
    /// `started` is the upload an object-store driver began: the connection
    /// may have been lost since, so a retry finishes what the server has of
    /// the message, or looks for it there, before it uploads it again.
    Append {
        mailbox: MailboxId,
        items: Vec<MessageId>,
        #[serde(default)]
        sources: Vec<Sourced>,
        #[serde(default)]
        started: Option<Started>,
    },
    /// Subscribe to, or unsubscribe from, a mailbox. Kind
    /// [`OpKind::Subscribe`].
    Subscribe {
        mailbox: MailboxId,
        subscribed: bool,
    },
    /// Mark read every message of a mailbox that the server held when the
    /// change was queued: those with a uid up to `up_to`, of `uid_validity`.
    /// Kind [`OpKind::MarkRead`].
    MarkRead {
        mailbox: MailboxId,
        up_to: Uid,
        #[serde(default)]
        uid_validity: Option<u32>,
    },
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

/// An upload of [`Op::Append`] whose answer has yet to be recorded.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct Started {
    pub(crate) id: MessageId,
    /// The flags the message was uploaded with. What differs from them here
    /// by the time it lands is still to be told to the server.
    pub(crate) flags: MessageFlags,
    /// The id the server gave the message, which may not be all there yet;
    /// `None` until it is known.
    #[serde(default)]
    pub(crate) remote: Option<String>,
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

    /// Whether the person is not told that the server refused it.
    pub(crate) fn is_quiet(&self) -> bool {
        matches!(self, Self::Move { quiet: true, .. })
    }

    /// The operation as storage queues it for the account.
    pub(crate) fn to_queue(&self, account: AccountId, now: i64) -> Result<NewOp, StorageError> {
        Ok(NewOp {
            account,
            kind: self.kind(),
            payload: serde_json::to_vec(self).map_err(StorageError::backend)?,
            queued_at: now,
        })
    }

    /// Appends the operation to the account's queue and tells subscribers.
    pub(crate) fn enqueue(
        &self,
        storage: &mut Locked<'_>,
        account: AccountId,
        now: i64,
    ) -> Result<QueuedOp, Error> {
        let new = self.to_queue(account, now)?;
        let queued = storage.enqueue_op(new.account, new.kind, new.payload, new.queued_at)?;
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

    /// Where the messages were that the operation takes from their mailbox
    /// or copies.
    fn origins(&self) -> Vec<&Origin> {
        match self {
            Self::Move { items, .. } | Self::Delete { items } => items.iter().collect(),
            Self::Copy { items, .. } => items.iter().map(|copied| &copied.origin).collect(),
            _ => Vec::new(),
        }
    }

    /// The mailboxes whose messages or settings the operation reads or
    /// changes: another one that names any of them has to keep its place
    /// before or after it.
    pub(crate) fn mailboxes(&self) -> Vec<MailboxId> {
        match self {
            Self::Move { items, to, .. } => items
                .iter()
                .map(|origin| origin.mailbox)
                .chain([*to])
                .collect(),
            Self::Copy { items, to } => items
                .iter()
                .map(|copied| copied.origin.mailbox)
                .chain([*to])
                .collect(),
            Self::Delete { items } => items.iter().map(|origin| origin.mailbox).collect(),
            Self::DeleteMailbox { mailbox, .. } => mailbox.iter().copied().collect(),
            Self::Append { mailbox, .. }
            | Self::Expunge { mailbox, .. }
            | Self::StoreExpunge { mailbox, .. }
            | Self::CreateMailbox { mailbox, .. }
            | Self::RenameMailbox { mailbox, .. }
            | Self::Subscribe { mailbox, .. }
            | Self::MarkRead { mailbox, .. }
            | Self::StoreMarkRead { mailbox, .. }
            | Self::SetColor { mailbox, .. } => vec![*mailbox],
        }
    }

    /// Whether the operation changes the folder tree. Names and places in it
    /// build on each other, so these operations keep their order whatever
    /// folders they name.
    pub(crate) fn changes_tree(&self) -> bool {
        matches!(
            self,
            Self::CreateMailbox { .. } | Self::RenameMailbox { .. } | Self::DeleteMailbox { .. }
        )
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

/// Leaves `messages` where they are once the outbox entries that forward
/// them are sent: something else that was to be done with them first was
/// not.
pub(crate) fn forget_filings(
    storage: &mut dyn Storage,
    account: AccountId,
    messages: &[MessageId],
) -> Result<(), Error> {
    for entry in storage.outbox(Some(account))? {
        if entry
            .filing
            .is_some_and(|filing| messages.contains(&filing.message))
        {
            storage.set_outbox_filing(entry.item.id, None)?;
        }
    }
    Ok(())
}

/// Has messages that are back where `items` say they were count from when
/// they had reached that mailbox, not from the move taken back.
pub(crate) fn restore_saved<'a>(
    storage: &mut dyn Storage,
    items: impl Iterator<Item = &'a Origin>,
) -> Result<(), StorageError> {
    let mut times: BTreeMap<Option<i64>, Vec<MessageId>> = BTreeMap::new();
    for item in items {
        if let Some(saved) = item.saved {
            times.entry(saved).or_default().push(item.id);
        }
    }
    for (saved, ids) in times {
        storage.set_saved(&ids, saved)?;
    }
    Ok(())
}

/// Has the queued operations that would destroy `items` where they came from
/// leave them there: they were to go elsewhere first and did not. A deletion
/// left with nothing to delete is off the queue. Nor do they leave it once
/// they are forwarded.
///
/// Emptying a mailbox names what it keeps by uid. When the server renumbered
/// the mailbox between `items` and that, no uid says which they are, so the
/// emptying loses its UIDVALIDITY and is not carried out.
pub(crate) fn spare(
    storage: &mut dyn Storage,
    account: AccountId,
    items: &[Origin],
) -> Result<(), Error> {
    let messages: Vec<MessageId> = items.iter().map(|origin| origin.id).collect();
    forget_filings(storage, account, &messages)?;
    for (entry, mut op) in queued(storage, account)? {
        let changed = match &mut op {
            Op::Delete { items: deleted } => {
                let before = deleted.len();
                deleted.retain(|item| !items.iter().any(|spared| spared.same_place(item)));
                if deleted.is_empty() {
                    storage.finish_op(entry.id)?;
                    continue;
                }
                deleted.len() < before
            }
            Op::Expunge {
                mailbox,
                keep,
                uid_validity,
                ..
            } => {
                let here = || items.iter().filter(|origin| origin.mailbox == *mailbox);
                if here().any(|origin| !current(origin.uid_validity, *uid_validity)) {
                    uid_validity.take().is_some()
                } else {
                    add_new(keep, here().map(|origin| origin.uid))
                }
            }
            Op::StoreExpunge { mailbox, keep, .. } => add_new(
                keep,
                items
                    .iter()
                    .filter(|origin| origin.mailbox == *mailbox)
                    .filter_map(|origin| origin.remote_id.clone()),
            ),
            _ => false,
        };
        if changed {
            op.checkpoint(storage, entry.id)?;
        }
    }
    Ok(())
}

/// Adds those of `more` that `list` lacks; whether there were any.
fn add_new<T: PartialEq>(list: &mut Vec<T>, more: impl Iterator<Item = T>) -> bool {
    let before = list.len();
    for item in more {
        if !list.contains(&item) {
            list.push(item);
        }
    }
    list.len() > before
}

/// The queued deletion of a mailbox that storage has deleted already.
pub(crate) struct Deletion {
    pub(crate) remote: String,
    pub(crate) uid_validity: Option<u32>,
}

/// The UIDVALIDITY that tells the folder `stored` from a later one of its
/// name. One that only holds others now has none, whatever it had before:
/// the server does not give it. A folder with mail in it may still get that
/// name before the operation goes out, which a deletion has to look for.
fn told_by(stored: &StoredMailbox) -> Option<u32> {
    stored.uid_validity.filter(|_| stored.mailbox.selectable)
}

/// The renaming of the folder `stored` to `name` under `parent` on its
/// server, to be queued before storage renames it.
pub(crate) fn renaming(
    storage: &mut dyn Storage,
    stored: &StoredMailbox,
    parent: Option<MailboxId>,
    name: &str,
) -> Result<Op, Error> {
    let mailbox = &stored.mailbox;
    let mut left = folders_above(storage, mailbox.account, mailbox.id)?;
    if let Some(parent) = parent {
        let kept = folders_above(storage, mailbox.account, parent)?;
        left = left.zip(kept).map(|(mut left, kept)| {
            left.retain(|above| *above != parent && !kept.contains(above));
            left
        });
    }
    Ok(Op::RenameMailbox {
        mailbox: mailbox.id,
        parent,
        name: name.to_owned(),
        was: mailbox.path.clone(),
        left,
        uid_validity: told_by(stored),
    })
}

/// The deletion of the folder `stored` on its server, to be queued before
/// storage deletes it.
pub(crate) fn deletion(storage: &mut dyn Storage, stored: &StoredMailbox) -> Result<Op, Error> {
    let mailbox = &stored.mailbox;
    let mut above = folders_above(storage, mailbox.account, mailbox.id)?;
    for (_, op) in queued(storage, mailbox.account)? {
        // A move that has yet to go out is not sent for a deleted folder: on
        // the server it stays where it was.
        if let Op::RenameMailbox {
            mailbox: moved,
            left,
            ..
        } = op
            && moved == mailbox.id
        {
            above = above.zip(left).map(|(above, left)| [above, left].concat());
        }
    }
    Ok(Op::DeleteMailbox {
        remote: stored.remote.clone(),
        mailbox: Some(mailbox.id),
        uid_validity: told_by(stored),
        above,
        container: !mailbox.selectable,
    })
}

/// The folders `mailbox` is in, at any depth: those whose deletion may take
/// it along on the server (Graph deletes what is below a folder for good).
/// Folders that are deleted here and still queued to be deleted there count.
/// `None` when a deletion queued by an older version, which does not say
/// where its folder was, leaves that open.
///
/// Labels that are nested by name only are deleted one by one, and an IMAP
/// server keeps what is below a deleted mailbox (RFC 9051 §6.3.5): for these
/// there are none.
pub(crate) fn folders_above(
    storage: &mut dyn Storage,
    account: AccountId,
    mailbox: MailboxId,
) -> Result<Option<Vec<MailboxId>>, Error> {
    let stored = storage.mailboxes(Some(account))?;
    let labels = storage
        .account(account)?
        .and_then(|account| account.settings)
        .is_some_and(|settings| folders_are_labels(&settings));
    let deletions: Vec<_> = queued(storage, account)?
        .into_iter()
        .filter_map(|(_, op)| match op {
            Op::DeleteMailbox {
                remote,
                mailbox,
                above,
                ..
            } => Some((remote, mailbox, above)),
            _ => None,
        })
        .collect();
    let mut found = Vec::new();
    let mut pending = vec![mailbox];
    while let Some(id) = pending.pop() {
        let parents = if let Some(here) = stored.iter().find(|stored| stored.mailbox.id == id) {
            let Some(remote) = &here.parent_remote else {
                continue;
            };
            if let Some(parent) = stored.iter().find(|stored| stored.remote == *remote) {
                Some(vec![parent.mailbox.id])
            } else if let Some((_, deleted, _)) = deletions.iter().find(|(name, ..)| name == remote)
            {
                deleted.map(|id| vec![id])
            } else {
                continue;
            }
        } else if let Some((_, _, above)) = deletions
            .iter()
            .rev()
            // Deleted again after it came back, it is where it was then.
            .find(|(_, deleted, _)| *deleted == Some(id))
        {
            above.clone()
        } else if deletions.iter().any(|(_, deleted, _)| deleted.is_none()) {
            // One of these may be its own.
            return Ok(None);
        } else {
            continue;
        };
        if labels {
            break;
        }
        let Some(parents) = parents else {
            return Ok(None);
        };
        for parent in parents {
            if parent != mailbox && !found.contains(&parent) {
                found.push(parent);
                pending.push(parent);
            }
        }
    }
    Ok(Some(found))
}

/// Whether the queued operation `id` was given up since it was read.
pub(crate) fn given_up(storage: &dyn Storage, account: AccountId, id: OpId) -> Result<bool, Error> {
    Ok(storage
        .queued_ops(account)?
        .iter()
        .any(|queued| queued.id == id && queued.discarded))
}

/// Whether `op`, queued as `entry`, is the deletion of a folder that was
/// given up since it was read. It changes nothing on the server, so nothing
/// has to wait for it.
pub(crate) fn is_kept(storage: &dyn Storage, entry: &QueuedOp, op: &Op) -> Result<bool, Error> {
    Ok(matches!(op, Op::DeleteMailbox { .. }) && given_up(storage, entry.account, entry.id)?)
}

/// Stores the folders of `listing` that are not stored but that queued
/// operations still name, under the ids these know them by: a folder whose
/// deletion was given up is listed again while what was to leave it first
/// waits, and has to be the same folder to it. Returns whether there were
/// any.
///
/// An IMAP mailbox is known by its name, which another one can have by now.
/// It is stored with the UIDVALIDITY of the old one, so the next sync finds
/// it renumbered, and what is queued for the old uids does not touch it.
pub(crate) fn restore_folders(
    storage: &mut dyn Storage,
    account: AccountId,
    queued: &[(QueuedOp, Op)],
    listing: &[MailboxRecord],
) -> Result<bool, Error> {
    let mut named: HashMap<&str, (MailboxId, Option<u32>)> = HashMap::new();
    for (_, op) in queued {
        if let Op::DeleteMailbox {
            remote,
            mailbox: Some(mailbox),
            uid_validity,
            ..
        } = op
        {
            named.insert(remote, (*mailbox, *uid_validity));
        }
        for origin in op.origins() {
            if let Some(remote) = &origin.mailbox_remote {
                named.insert(remote, (origin.mailbox, origin.uid_validity));
            }
        }
    }
    let mut restored = false;
    if named.is_empty() {
        return Ok(restored);
    }
    for record in listing {
        if let Some((mailbox, uid_validity)) = named.get(record.remote.as_str()) {
            restored |= storage.restore_mailbox(*mailbox, account, record, *uid_validity)?;
        }
    }
    Ok(restored)
}

/// The queued deletion of `mailbox`: what is left to know it by on the
/// server for the operations queued before it.
pub(crate) fn deletion_of(
    storage: &mut dyn Storage,
    account: AccountId,
    mailbox: MailboxId,
) -> Result<Option<Deletion>, Error> {
    Ok(queued(storage, account)?
        .into_iter()
        .find_map(|(_, op)| match op {
            Op::DeleteMailbox {
                remote,
                mailbox: Some(deleted),
                uid_validity,
                ..
            } if deleted == mailbox => Some(Deletion {
                remote,
                uid_validity,
            }),
            _ => None,
        }))
}

/// The messages stored in `mailbox` that queued operations have yet to put
/// there on the server.
pub(crate) fn arriving(
    storage: &dyn Storage,
    account: AccountId,
    mailbox: MailboxId,
) -> Result<Vec<MessageId>, Error> {
    Ok(arrivals(storage, account, mailbox)?
        .into_iter()
        .map(|(id, _)| id)
        .collect())
}

/// [`arriving`], each with whether it is a copy of a message of the account.
pub(crate) fn arrivals(
    storage: &dyn Storage,
    account: AccountId,
    mailbox: MailboxId,
) -> Result<Vec<(MessageId, bool)>, Error> {
    let mut arriving = Vec::new();
    for op in storage.queued_ops(account)?.iter().filter_map(Op::decode) {
        match op {
            Op::Move { items, to, .. } if to == mailbox => {
                arriving.extend(items.iter().map(|origin| (origin.id, false)));
            }
            Op::Copy { items, to } if to == mailbox => {
                arriving.extend(items.iter().map(|copied| (copied.copy, true)));
            }
            Op::Append {
                mailbox: to, items, ..
            } if to == mailbox => arriving.extend(items.into_iter().map(|id| (id, false))),
            _ => {}
        }
    }
    Ok(arriving)
}

/// The path `mailbox` has on the server when the operation `at` is carried
/// out: storage shows the renames queued after it already. `None` when the
/// mailbox is gone.
pub(crate) fn path_at(
    storage: &mut dyn Storage,
    account: AccountId,
    mailbox: MailboxId,
    at: OpId,
) -> Result<Option<Vec<String>>, Error> {
    let mut paths: HashMap<MailboxId, Vec<String>> = storage
        .mailboxes(Some(account))?
        .into_iter()
        .map(|stored| (stored.mailbox.id, stored.mailbox.path))
        .collect();
    let later = queued(storage, account)?;
    for (_, op) in later.iter().rev().take_while(|(entry, _)| entry.id != at) {
        let Op::RenameMailbox {
            mailbox: renamed,
            was,
            ..
        } = op
        else {
            continue;
        };
        let Some(now) = paths.get(renamed).cloned() else {
            continue;
        };
        for path in paths.values_mut() {
            let before = path
                .strip_prefix(now.as_slice())
                .map(|tail| was.iter().chain(tail).cloned().collect());
            if let Some(before) = before {
                *path = before;
            }
        }
    }
    Ok(paths.remove(&mailbox))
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

/// Local work must survive a failed upload. Only provisional copies are
/// at risk. A queued move can be rolled back in place, and the original
/// of a transfer can still acquire work while its copy is being sent.
pub(crate) fn ensure_durable(storage: &dyn Storage, ids: &[MessageId]) -> Result<(), Error> {
    let accounts = storage.pending_accounts(ids)?;
    if accounts.is_empty() {
        return Ok(());
    }
    let selected: HashSet<_> = ids.iter().copied().collect();
    for account in accounts {
        for entry in storage.queued_ops(account)? {
            if !matches!(entry.kind, OpKind::Append | OpKind::Copy) {
                continue;
            }
            let pending = match Op::decode(&entry) {
                Some(Op::Append { items, .. }) => items.iter().any(|id| selected.contains(id)),
                Some(Op::Copy { items, .. }) => {
                    items.iter().any(|copy| selected.contains(&copy.copy))
                }
                // An unreadable queue must not be taken as proof of delivery.
                None => true,
                _ => false,
            };
            if pending {
                return Err(Error::CopyPending);
            }
        }
    }
    Ok(())
}

/// The messages, of any account, that are moving to another account: their
/// copy waits in a queue for its server, and the original goes once the
/// server holds it. Until then no structural change to the original is
/// accepted. A transfer given up holds nothing: its originals stay, whether
/// or not the server took the copies.
pub(crate) fn in_flight(storage: &dyn Storage) -> Result<HashSet<MessageId>, Error> {
    let mut sources = HashSet::new();
    for account in storage.accounts()? {
        for queued in storage.queued_ops(account.id)? {
            if queued.discarded {
                continue;
            }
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

/// As [`tally`], with the unread ones as the server counts them.
fn tally_there<'a>(origins: impl Iterator<Item = &'a Origin>) -> (i64, i64) {
    origins.fold((0, 0), |(total, unread), origin| {
        (total + 1, unread + i64::from(origin.counts_unread()))
    })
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

/// How many queued operations need the mailbox `account` opens: those of
/// its own queue, and the moves of its messages to other accounts, which
/// remove the originals from it once the copies have arrived.
pub(crate) fn waiting(storage: &dyn Storage, account: AccountId) -> Result<usize, Error> {
    let mut waiting = 0;
    for other in storage.accounts()? {
        for queued in storage.queued_ops(other.id)? {
            if queued.discarded {
                continue;
            }
            let needed = if other.id == account {
                true
            } else if let Some(Op::Append { sources, .. }) = Op::decode(&queued) {
                holds_any(storage, account, &sources)?
            } else {
                false
            };
            waiting += usize::from(needed);
        }
    }
    Ok(waiting)
}

/// Whether one of the originals of `sources` is a message of `account`.
fn holds_any(
    storage: &dyn Storage,
    account: AccountId,
    sources: &[Sourced],
) -> Result<bool, Error> {
    for sourced in sources {
        if let Some(at) = storage.message_location(sourced.source)?
            && let Some(stored) = storage.mailbox(at.mailbox)?
            && stored.mailbox.account == account
        {
            return Ok(true);
        }
    }
    Ok(false)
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

/// Gives up a queued operation in its place in the queue: the driver takes
/// it back when it comes to it.
pub(crate) fn discard(storage: &mut Locked<'_>, queued: &QueuedOp) -> Result<(), Error> {
    storage.discard_op(queued.id)?;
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

/// The messages marked read or unread here that the server has yet to hear
/// of, each with what that does to an unread count the server gives.
pub(crate) fn unsent_reads(
    storage: &dyn Storage,
    account: AccountId,
) -> Result<Vec<(DirtyMessage, i64)>, Error> {
    Ok(storage
        .dirty_messages(account)?
        .into_iter()
        .filter(|message| message.edits.flags.seen && !message.edits.unsure)
        .map(|message| {
            let unread = if message.flags.seen { -1 } else { 1 };
            (message, unread)
        })
        .collect())
}

/// Moves the counts of `mailbox`, as its server just gave them, by what the
/// messages marked read or unread here and the queued operations are still
/// to change there.
pub(crate) fn recount(
    storage: &mut dyn Storage,
    account: AccountId,
    mailbox: MailboxId,
) -> Result<(), Error> {
    // What was queued before the server renumbered the mailbox does not
    // change the messages it has now.
    let stored = storage
        .mailbox(mailbox)?
        .and_then(|stored| stored.uid_validity);
    let marked = unsent_reads(storage, account)?
        .iter()
        .filter(|(message, _)| message.mailbox == mailbox)
        .map(|(_, unread)| unread)
        .sum();
    shift_counts(storage, mailbox, 0, marked)?;
    let leaves =
        |origin: &&Origin| origin.mailbox == mailbox && current(origin.uid_validity, stored);
    // What arrives and leaves again has to cancel out, so both count a
    // message as the server does. Those still here are put right at the end.
    let mut arrived: HashMap<MessageId, bool> = HashMap::new();
    for (_, op) in queued(storage, account)? {
        match op {
            Op::Move { items, to, .. } => {
                let (total, unread) = tally_there(items.iter().filter(leaves));
                shift_counts(storage, mailbox, -total, -unread)?;
                if to == mailbox {
                    let (total, unread) = tally_there(items.iter());
                    shift_counts(storage, mailbox, total, unread)?;
                    arrived.extend(items.iter().map(|item| (item.id, item.counts_unread())));
                }
            }
            Op::Copy { items, to } if to == mailbox => {
                let (total, unread) = tally_there(items.iter().map(|copied| &copied.origin));
                shift_counts(storage, mailbox, total, unread)?;
                arrived.extend(
                    items
                        .iter()
                        .map(|copied| (copied.copy, copied.origin.counts_unread())),
                );
            }
            Op::Append {
                mailbox: to, items, ..
            } if to == mailbox => {
                for id in items {
                    let Some(location) = storage.message_location(id)? else {
                        continue;
                    };
                    let unread = Origin::of(id, &location).counts_unread();
                    shift_counts(storage, mailbox, 1, i64::from(unread))?;
                    arrived.insert(id, unread);
                }
            }
            Op::Delete { items } => {
                let (total, unread) = tally_there(items.iter().filter(leaves));
                shift_counts(storage, mailbox, -total, -unread)?;
            }
            Op::Expunge {
                mailbox: emptied,
                uid_validity,
                ..
            } if emptied == mailbox && current(uid_validity, stored) => {
                arrived.clear();
                // What is stored came after it was emptied here.
                let left = storage.refs_in(mailbox, 1..=Uid::MAX)?;
                let unread = left.iter().filter(|message| !message.flags.seen).count();
                let total = u32::try_from(left.len()).unwrap_or(u32::MAX);
                storage.set_mailbox_counts(
                    mailbox,
                    total,
                    u32::try_from(unread).unwrap_or(u32::MAX),
                )?;
            }
            Op::MarkRead {
                mailbox: read,
                uid_validity,
                ..
            } if read == mailbox && current(uid_validity, stored) => {
                arrived.clear();
                // Below its last uid only those marked unread here since.
                let unread = storage
                    .refs_in(mailbox, 1..=Uid::MAX)?
                    .iter()
                    .filter(|message| !message.flags.seen)
                    .count();
                let total = storage
                    .mailbox(mailbox)?
                    .map_or(0, |stored| stored.mailbox.total);
                storage.set_mailbox_counts(
                    mailbox,
                    total,
                    u32::try_from(unread).unwrap_or(u32::MAX).min(total),
                )?;
            }
            _ => {}
        }
    }
    let mut marked = 0;
    for (id, unread) in arrived {
        if let Some(location) = storage.message_location(id)?
            && location.mailbox == mailbox
        {
            marked += i64::from(!location.flags.seen) - i64::from(unread);
        }
    }
    shift_counts(storage, mailbox, 0, marked)?;
    Ok(())
}

/// What the queued operations are still to change in the counts an object
/// store gives for its folders.
#[derive(Default)]
pub(crate) struct Unsettled {
    /// By folder, how many messages come in, and how many unread ones.
    shifts: HashMap<MailboxId, (i64, i64)>,
    /// The folders of which that cannot be told.
    unknown: HashSet<MailboxId>,
}

impl Unsettled {
    /// `unsent` are the server ids of the messages in [`unsent_reads`], which
    /// the caller counts in every folder that shows them.
    pub(crate) fn of(
        storage: &dyn Storage,
        unsent: &HashMap<String, i64>,
        queued: &[(QueuedOp, Op)],
    ) -> Result<Self, Error> {
        let mut unsettled = Self::default();
        let mut last_left: HashMap<MessageId, usize> = HashMap::new();
        for (index, (_, op)) in queued.iter().enumerate() {
            if let Op::Move { items, .. } | Op::Delete { items } = op {
                last_left.extend(items.iter().map(|item| (item.id, index)));
            }
        }
        // As the server counts it now: it may have been told since the
        // operation was queued.
        let unread_there = |origin: &Origin| -> Result<bool, Error> {
            Ok(match storage.message_location(origin.id)? {
                Some(location) => Origin::of(origin.id, &location).counts_unread(),
                None => origin.counts_unread(),
            })
        };
        // A message that is gone though nothing queued later took it away
        // joined one the folder has already, which the server counts.
        let landed = |id: MessageId, index: usize| -> Result<bool, Error> {
            Ok(last_left.get(&id).is_some_and(|&left| left > index)
                || storage.message_location(id)?.is_some())
        };
        let mut arrived: HashMap<MessageId, bool> = HashMap::new();
        for (index, (_, op)) in queued.iter().enumerate() {
            match op {
                Op::Move { items, to, .. } => {
                    for item in items {
                        let unread = unread_there(item)?;
                        unsettled.shift(item.mailbox, -1, unread);
                        if landed(item.id, index)? {
                            unsettled.shift(*to, 1, unread);
                            arrived.insert(item.id, unread);
                        }
                    }
                }
                Op::Delete { items } => {
                    for item in items {
                        unsettled.shift(item.mailbox, -1, unread_there(item)?);
                    }
                }
                Op::Copy { items, to } => {
                    for item in items {
                        match item.phase {
                            CopyPhase::Ready if landed(item.copy, index)? => {
                                let unread = unread_there(&item.origin)?;
                                unsettled.shift(*to, 1, unread);
                                arrived.insert(item.copy, unread);
                            }
                            CopyPhase::Started => {
                                unsettled.unknown.insert(*to);
                            }
                            // Not shown here: the server's count has it if
                            // it was made.
                            CopyPhase::Ready | CopyPhase::Uncertain => {}
                        }
                    }
                }
                Op::Append {
                    mailbox,
                    items,
                    started,
                    ..
                } => {
                    // The server may have the message already.
                    if started.is_some() {
                        unsettled.unknown.insert(*mailbox);
                    }
                    for &id in items {
                        if let Some(location) = storage.message_location(id)? {
                            let unread = Origin::of(id, &location).counts_unread();
                            unsettled.shift(*mailbox, 1, unread);
                            arrived.insert(id, unread);
                        }
                    }
                }
                // How far the server is with these is not known.
                Op::StoreExpunge { mailbox, .. } | Op::StoreMarkRead { mailbox, .. } => {
                    unsettled.unknown.insert(*mailbox);
                }
                _ => {}
            }
        }
        // [`unsent_reads`] leaves out what is still on its way. A copy that
        // is the same object on the server as its original is not: it is
        // counted with that one.
        for (id, unread) in arrived {
            if let Some(location) = storage.message_location(id)?
                && !location
                    .remote_id
                    .as_ref()
                    .is_some_and(|remote| unsent.contains_key(remote))
            {
                let marked = i64::from(!location.flags.seen) - i64::from(unread);
                unsettled.shifts.entry(location.mailbox).or_default().1 += marked;
            }
        }
        Ok(unsettled)
    }

    fn shift(&mut self, mailbox: MailboxId, by: i64, unread: bool) {
        let shift = self.shifts.entry(mailbox).or_default();
        shift.0 += by;
        if unread {
            shift.1 += by;
        }
    }

    /// By how much the total and the unread count of `mailbox` differ from
    /// what the server says. `None` when that cannot be told.
    pub(crate) fn in_mailbox(&self, mailbox: MailboxId) -> Option<(i64, i64)> {
        (!self.unknown.contains(&mailbox))
            .then(|| self.shifts.get(&mailbox).copied().unwrap_or_default())
    }
}

/// `count` moved by `by`, never below zero.
pub(crate) fn shifted(count: u32, by: i64) -> u32 {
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
            uid_validity: Some(7),
            remote_id: None,
            mailbox_remote: None,
            unread: true,
            unread_there: Some(true),
            keywords: vec!["work".to_owned()],
            flags: None,
            saved: Some(None),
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
                quiet: true,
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
                uid_validity: Some(7),
                arriving: vec![Fingerprint {
                    message_id: Some("a@example.com".to_owned()),
                    size: 120,
                    date: 1_700_000_000,
                    subject: "Hello".to_owned(),
                }],
                keep: vec![12],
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
                left: Some(vec![MailboxId::new(4)]),
                uid_validity: Some(7),
            },
            Op::DeleteMailbox {
                remote: "Old".to_owned(),
                mailbox: Some(MailboxId::new(6)),
                uid_validity: Some(7),
                above: Some(vec![MailboxId::new(5)]),
                container: true,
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
