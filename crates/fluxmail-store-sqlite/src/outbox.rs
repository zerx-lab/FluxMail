//! The outbox: messages waiting to be sent or stored as drafts, with the raw
//! MIME they go out as.

use std::collections::HashMap;

use fluxmail_engine::{
    CopyState, DsnNotify, DsnRequest, DsnReturn, Envelope, Filing, HiddenCopy, InvitationDispatch,
    NewCopy, NewOutbox, OutboxEntry, OutboxPhase, Schedule, StorageError, StoredPart, accepted,
    partial, undelivered,
};
use fluxmail_proto::{
    AccountId, ComposeId, DeliverBy, MessageId, OutboxId, OutboxItem, OutboxState, Priority,
};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseConnection, EntityTrait,
    FromQueryResult, QueryFilter, QueryOrder, QuerySelect, Select, Set,
};
use serde::{Deserialize, Serialize};

use crate::convert::{Refused, decode, encode};
use crate::db::{backend, write};
use crate::entity::{account, outbox, outbox_copy};

/// The envelope and engine-only checkpoints, kept together in one JSON value.
#[derive(Serialize, Deserialize)]
struct EnvelopeRow {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    dispatch: Option<InvitationDispatch>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    meeting: Option<fluxmail_engine::InvitationProof>,
    from: String,
    recipients: Vec<String>,
    dsn: Option<DsnRow>,
    #[serde(default)]
    require_tls: bool,
    #[serde(default)]
    priority: Option<Priority>,
    #[serde(default)]
    deliver_by: Option<DeliverBy>,
    #[serde(default)]
    identity: Option<String>,
    #[serde(default)]
    receipt_for: Option<MessageId>,
    #[serde(default)]
    phase: OutboxPhase,
    #[serde(default)]
    schedule: Option<Schedule>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    stored_parts: Vec<StoredPart>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    filing: Option<Filing>,
    #[serde(default)]
    uncertain: bool,
    /// A send may reach a recipient before its phase says Submitted (split
    /// SMTP), or after the server releases a timed hold. Keep that fact in
    /// the same checkpoint, independent of the auxiliary recent-use write.
    #[serde(default)]
    delivered: bool,
    #[serde(default)]
    reached: bool,
}

#[derive(Serialize, Deserialize)]
struct DsnRow {
    notify: NotifyRow,
    ret: Option<ReturnRow>,
    envelope_id: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum NotifyRow {
    Never,
    On {
        success: bool,
        failure: bool,
        delay: bool,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ReturnRow {
    Full,
    Headers,
}

fn envelope_text(
    envelope: Envelope,
    receipt_for: Option<MessageId>,
    phase: OutboxPhase,
    schedule: Option<Schedule>,
    dispatch: Option<InvitationDispatch>,
    meeting: Option<fluxmail_engine::InvitationProof>,
) -> Result<String, StorageError> {
    encode(&EnvelopeRow {
        dispatch,
        meeting,
        from: envelope.from,
        recipients: envelope.recipients,
        require_tls: envelope.require_tls,
        priority: envelope.priority,
        deliver_by: envelope.deliver_by,
        stored_parts: envelope.stored_parts,
        identity: envelope.identity,
        receipt_for,
        phase,
        schedule,
        filing: None,
        uncertain: false,
        delivered: false,
        reached: false,
        dsn: envelope.dsn.map(|dsn| DsnRow {
            notify: match dsn.notify {
                DsnNotify::Never => NotifyRow::Never,
                DsnNotify::On {
                    success,
                    failure,
                    delay,
                } => NotifyRow::On {
                    success,
                    failure,
                    delay,
                },
            },
            ret: dsn.ret.map(|ret| match ret {
                DsnReturn::Full => ReturnRow::Full,
                DsnReturn::Headers => ReturnRow::Headers,
            }),
            envelope_id: dsn.envelope_id,
        }),
    })
}

impl EnvelopeRow {
    fn into_envelope(self) -> Envelope {
        Envelope {
            from: self.from,
            recipients: self.recipients,
            require_tls: self.require_tls,
            identity: self.identity,
            hold_until: None,
            deliver_by: self.deliver_by,
            stored_parts: self.stored_parts,
            priority: self.priority,
            dsn: self.dsn.map(|dsn| DsnRequest {
                notify: match dsn.notify {
                    NotifyRow::Never => DsnNotify::Never,
                    NotifyRow::On {
                        success,
                        failure,
                        delay,
                    } => DsnNotify::On {
                        success,
                        failure,
                        delay,
                    },
                },
                ret: dsn.ret.map(|ret| match ret {
                    ReturnRow::Full => DsnReturn::Full,
                    ReturnRow::Headers => DsnReturn::Headers,
                }),
                envelope_id: dsn.envelope_id,
            }),
        }
    }
}

/// A client's compose id is any `u64`; the database keeps the same 64 bits
/// as an `i64`.
fn compose_to_db(compose: ComposeId) -> i64 {
    i64::from_ne_bytes(compose.0.to_ne_bytes())
}

fn compose_from_db(value: i64) -> ComposeId {
    ComposeId(u64::from_ne_bytes(value.to_ne_bytes()))
}

/// An outbox row without its raw bytes.
#[derive(Debug, FromQueryResult)]
struct Row {
    id: i64,
    compose: i64,
    account_id: i64,
    kind: String,
    subject: String,
    recipients: String,
    envelope: String,
    replaces: Option<i64>,
    reply_of: Option<i64>,
    forward_of: Option<i64>,
    queued_at: i64,
    state: String,
    attempts: u32,
}

impl Row {
    /// The entry with its copies read from the database.
    fn load(self, db: &impl ConnectionTrait) -> Result<OutboxEntry, StorageError> {
        let copies = copies(db, Some(self.id))?.remove(&self.id);
        self.into_entry(copies.unwrap_or_default())
    }

    fn into_entry(self, copies: Vec<HiddenCopy>) -> Result<OutboxEntry, StorageError> {
        let mut envelope: EnvelopeRow = decode(&self.envelope)?;
        let state = decode(&self.state)?;
        let kind = decode(&self.kind)?;
        Ok(OutboxEntry {
            delivered: envelope.delivered,
            item: {
                let (undo, scheduled) = envelope.phase.show(envelope.schedule);
                OutboxItem {
                    id: OutboxId::new(self.id),
                    compose: compose_from_db(self.compose),
                    account: AccountId::new(self.account_id),
                    kind,
                    subject: self.subject,
                    to: decode(&self.recipients)?,
                    queued_at: self.queued_at,
                    accepted: accepted(kind, &envelope.phase, &copies, envelope.reached),
                    partial: partial(&envelope.phase, envelope.reached),
                    undelivered: undelivered(&copies, &state),
                    meeting_notice: envelope
                        .meeting
                        .and_then(fluxmail_engine::InvitationProof::notice),
                    invitation_reply: envelope.dispatch.as_ref().map(|reply| reply.choice.clone()),
                    state,
                    undo,
                    scheduled,
                }
            },
            dispatch: envelope.dispatch.take(),
            meeting: envelope.meeting,
            receipt_for: envelope.receipt_for,
            schedule: envelope.schedule,
            filing: envelope.filing,
            uncertain: envelope.uncertain,
            reached: envelope.reached,
            phase: std::mem::take(&mut envelope.phase),
            envelope: envelope.into_envelope(),
            replaces: self.replaces.map(MessageId::new),
            reply_of: self.reply_of.map(MessageId::new),
            forward_of: self.forward_of.map(MessageId::new),
            attempts: self.attempts,
            copies,
        })
    }
}

/// The copies of the entry `id`, or of every entry, by entry and in the
/// order they were queued in, without their raw bytes.
fn copies(
    db: &impl ConnectionTrait,
    id: Option<i64>,
) -> Result<HashMap<i64, Vec<HiddenCopy>>, StorageError> {
    use outbox_copy::Column;

    let mut query = outbox_copy::Entity::find().select_only().columns([
        Column::OutboxId,
        Column::Recipient,
        Column::State,
    ]);
    if let Some(id) = id {
        query = query.filter(Column::OutboxId.eq(id));
    }
    let mut found: HashMap<i64, Vec<HiddenCopy>> = HashMap::new();
    for (entry, recipient, state) in query
        .order_by_asc(Column::Id)
        .into_tuple::<(i64, String, String)>()
        .all(db)
        .map_err(backend)?
    {
        found.entry(entry).or_default().push(HiddenCopy {
            recipient,
            state: decode(&state)?,
        });
    }
    Ok(found)
}

fn select() -> Select<outbox::Entity> {
    use outbox::Column;

    outbox::Entity::find().select_only().columns([
        Column::Id,
        Column::Compose,
        Column::AccountId,
        Column::Kind,
        Column::Subject,
        Column::Recipients,
        Column::Envelope,
        Column::Replaces,
        Column::ReplyOf,
        Column::ForwardOf,
        Column::QueuedAt,
        Column::State,
        Column::Attempts,
    ])
}

pub(crate) fn enqueue(
    db: &DatabaseConnection,
    new: NewOutbox,
    copies: Vec<NewCopy>,
    dispatch: Option<InvitationDispatch>,
    supersedes: Option<OutboxId>,
    meeting: Option<fluxmail_engine::InvitationProof>,
    merge: Option<fluxmail_engine::NewMerge>,
) -> Result<OutboxEntry, StorageError> {
    write(db, |txn| {
        let known = account::Entity::find_by_id(new.account.get())
            .one(txn)
            .map_err(backend)?;
        if known.is_none() {
            return Err(StorageError::backend(Refused("no such account")));
        }
        if let Some(id) = supersedes
            && !get(txn, id)?.is_some_and(|prior| {
                dispatch
                    .as_ref()
                    .is_some_and(|reply| reply.may_replace(new.account, &prior))
            })
        {
            return Err(StorageError::backend(Refused(
                "the previous reply is not replaceable",
            )));
        }
        let envelope = envelope_text(
            new.envelope,
            new.receipt_for,
            new.phase,
            new.schedule,
            dispatch,
            meeting,
        )?;
        let row = outbox::ActiveModel {
            compose: Set(compose_to_db(new.compose)),
            account_id: Set(new.account.get()),
            kind: Set(encode(&new.kind)?),
            subject: Set(new.subject),
            recipients: Set(encode(&new.to)?),
            envelope: Set(envelope),
            replaces: Set(new.replaces.map(MessageId::get)),
            reply_of: Set(new.reply_of.map(MessageId::get)),
            forward_of: Set(new.forward_of.map(MessageId::get)),
            queued_at: Set(new.queued_at),
            state: Set(encode(&OutboxState::Queued)?),
            attempts: Set(0),
            raw: Set(new.raw),
            ..Default::default()
        }
        .insert(txn)
        .map_err(backend)?;
        if let Some(id) = supersedes
            && !delete(txn, id)?
        {
            return Err(StorageError::backend(Refused(
                "the previous reply disappeared",
            )));
        }
        let mut hidden = Vec::with_capacity(copies.len());
        for copy in copies {
            outbox_copy::Entity::insert(outbox_copy::ActiveModel {
                outbox_id: Set(row.id),
                recipient: Set(copy.recipient.clone()),
                state: Set(encode(&CopyState::Waiting)?),
                raw: Set(copy.raw),
                ..Default::default()
            })
            .exec(txn)
            .map_err(backend)?;
            hidden.push(HiddenCopy {
                recipient: copy.recipient,
                state: CopyState::Waiting,
            });
        }
        let entry = Row {
            id: row.id,
            compose: row.compose,
            account_id: row.account_id,
            kind: row.kind,
            subject: row.subject,
            recipients: row.recipients,
            envelope: row.envelope,
            replaces: row.replaces,
            reply_of: row.reply_of,
            forward_of: row.forward_of,
            queued_at: row.queued_at,
            state: row.state,
            attempts: row.attempts,
        }
        .into_entry(hidden)?;
        if let Some(merge) = merge {
            crate::merge::insert(txn, merge, &entry.item)?;
        }
        Ok(entry)
    })
}

pub(crate) fn list(
    db: &impl ConnectionTrait,
    account: Option<AccountId>,
) -> Result<Vec<OutboxEntry>, StorageError> {
    let mut query = select();
    if let Some(account) = account {
        query = query.filter(outbox::Column::AccountId.eq(account.get()));
    }
    let rows = query
        .order_by_asc(outbox::Column::QueuedAt)
        .order_by_asc(outbox::Column::Id)
        .into_model::<Row>()
        .all(db)
        .map_err(backend)?;
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let mut copies = copies(db, None)?;
    rows.into_iter()
        .map(|row| {
            let copies = copies.remove(&row.id).unwrap_or_default();
            row.into_entry(copies)
        })
        .collect()
}

pub(crate) fn get(
    db: &impl ConnectionTrait,
    id: OutboxId,
) -> Result<Option<OutboxEntry>, StorageError> {
    select()
        .filter(outbox::Column::Id.eq(id.get()))
        .into_model::<Row>()
        .one(db)
        .map_err(backend)?
        .map(|row| row.load(db))
        .transpose()
}

pub(crate) fn copy_raw(
    db: &impl ConnectionTrait,
    id: OutboxId,
    recipient: &str,
) -> Result<Option<Vec<u8>>, StorageError> {
    use outbox_copy::Column;

    outbox_copy::Entity::find()
        .select_only()
        .column(Column::Raw)
        .filter(Column::OutboxId.eq(id.get()))
        .filter(Column::Recipient.eq(recipient))
        .into_tuple::<Vec<u8>>()
        .one(db)
        .map_err(backend)
}

pub(crate) fn set_copy(
    db: &DatabaseConnection,
    id: OutboxId,
    recipient: &str,
    state: &CopyState,
) -> Result<Option<OutboxEntry>, StorageError> {
    use outbox_copy::Column;

    write(db, |txn| {
        let text = encode(state)?;
        outbox_copy::Entity::update_many()
            .set(outbox_copy::ActiveModel {
                state: Set(text.clone()),
                ..Default::default()
            })
            .filter(Column::OutboxId.eq(id.get()))
            .filter(Column::Recipient.eq(recipient))
            .filter(Column::State.ne(text))
            .exec(txn)
            .map_err(backend)?;
        get(txn, id)
    })
}

pub(crate) fn raw(
    db: &impl ConnectionTrait,
    id: OutboxId,
) -> Result<Option<Vec<u8>>, StorageError> {
    outbox::Entity::find()
        .select_only()
        .column(outbox::Column::Raw)
        .filter(outbox::Column::Id.eq(id.get()))
        .into_tuple::<Vec<u8>>()
        .one(db)
        .map_err(backend)
}

pub(crate) fn set_progress(
    db: &DatabaseConnection,
    id: OutboxId,
    state: Option<&OutboxState>,
    phase: Option<&OutboxPhase>,
) -> Result<Option<OutboxEntry>, StorageError> {
    write(db, |txn| {
        let Some(row) = select()
            .filter(outbox::Column::Id.eq(id.get()))
            .into_model::<Row>()
            .one(txn)
            .map_err(backend)?
        else {
            return Ok(None);
        };
        let state_text = state
            .map(encode)
            .transpose()?
            .filter(|text| *text != row.state);
        let mut envelope_text = None;
        if phase.is_some() || state == Some(&OutboxState::Working) {
            let mut envelope: EnvelopeRow = decode(&row.envelope)?;
            let released = state == Some(&OutboxState::Working)
                && matches!(envelope.phase, OutboxPhase::ServerHeld { .. });
            let changed = phase.is_some_and(|phase| *phase != envelope.phase);
            if let Some(phase) = phase.filter(|_| changed) {
                envelope.phase = phase.clone();
            }
            if changed || (released && !envelope.delivered) {
                envelope.delivered |= released
                    || accepted(decode(&row.kind)?, &envelope.phase, &[], envelope.reached);
                envelope_text = Some(encode(&envelope)?);
            }
        }
        if state_text.is_none() && envelope_text.is_none() {
            return row.load(txn).map(Some);
        }
        let attempted = state_text.is_some() && state == Some(&OutboxState::Working);
        let attempts = row.attempts + u32::from(attempted);
        let state = state_text.unwrap_or(row.state);
        let envelope = envelope_text.unwrap_or(row.envelope);
        outbox::Entity::update_many()
            .set(outbox::ActiveModel {
                state: Set(state.clone()),
                envelope: Set(envelope.clone()),
                attempts: Set(attempts),
                ..Default::default()
            })
            .filter(outbox::Column::Id.eq(id.get()))
            .exec(txn)
            .map_err(backend)?;
        Row {
            state,
            envelope,
            attempts,
            ..row
        }
        .load(txn)
        .map(Some)
    })
}

pub(crate) fn set_recipients(
    db: &DatabaseConnection,
    id: OutboxId,
    recipients: &[String],
) -> Result<Option<OutboxEntry>, StorageError> {
    write(db, |txn| {
        let Some(row) = select()
            .filter(outbox::Column::Id.eq(id.get()))
            .into_model::<Row>()
            .one(txn)
            .map_err(backend)?
        else {
            return Ok(None);
        };
        let mut envelope: EnvelopeRow = decode(&row.envelope)?;
        if envelope.recipients == recipients {
            return row.load(txn).map(Some);
        }
        recipients.clone_into(&mut envelope.recipients);
        envelope.delivered = true;
        envelope.reached = true;
        let text = encode(&envelope)?;
        outbox::Entity::update_many()
            .set(outbox::ActiveModel {
                envelope: Set(text.clone()),
                ..Default::default()
            })
            .filter(outbox::Column::Id.eq(id.get()))
            .exec(txn)
            .map_err(backend)?;
        Row {
            envelope: text,
            ..row
        }
        .load(txn)
        .map(Some)
    })
}

pub(crate) fn set_filing(
    db: &DatabaseConnection,
    id: OutboxId,
    filing: Option<Filing>,
) -> Result<bool, StorageError> {
    write(db, |txn| {
        let Some(row) = select()
            .filter(outbox::Column::Id.eq(id.get()))
            .into_model::<Row>()
            .one(txn)
            .map_err(backend)?
        else {
            return Ok(false);
        };
        let mut envelope: EnvelopeRow = decode(&row.envelope)?;
        if envelope.filing != filing {
            envelope.filing = filing;
            outbox::Entity::update_many()
                .set(outbox::ActiveModel {
                    envelope: Set(encode(&envelope)?),
                    ..Default::default()
                })
                .filter(outbox::Column::Id.eq(id.get()))
                .exec(txn)
                .map_err(backend)?;
        }
        Ok(true)
    })
}

pub(crate) fn set_uncertain(db: &DatabaseConnection, id: OutboxId) -> Result<(), StorageError> {
    write(db, |txn| {
        let Some(row) = select()
            .filter(outbox::Column::Id.eq(id.get()))
            .into_model::<Row>()
            .one(txn)
            .map_err(backend)?
        else {
            return Ok(());
        };
        let mut envelope: EnvelopeRow = decode(&row.envelope)?;
        if envelope.uncertain {
            return Ok(());
        }
        envelope.uncertain = true;
        outbox::Entity::update_many()
            .set(outbox::ActiveModel {
                envelope: Set(encode(&envelope)?),
                ..Default::default()
            })
            .filter(outbox::Column::Id.eq(id.get()))
            .exec(txn)
            .map_err(backend)?;
        Ok(())
    })
}

/// A person replying to an explicit local original. Keep this test the
/// same for moving the source and for recording a completed submission.
pub(crate) fn direct_reply(
    db: &impl ConnectionTrait,
    id: OutboxId,
) -> Result<Option<(MessageId, AccountId)>, StorageError> {
    // Most outgoing entries are not replies. Do not load their envelopes,
    // hidden copies or raw MIME as part of bookkeeping.
    let Some(row) = select()
        .filter(outbox::Column::Id.eq(id.get()))
        .filter(outbox::Column::ReplyOf.is_not_null())
        .into_model::<Row>()
        .one(db)
        .map_err(backend)?
    else {
        return Ok(None);
    };
    let entry = row.into_entry(Vec::new())?;
    Ok(match entry.reply_source() {
        Some(fluxmail_proto::ReplySource::Original(original)) => {
            Some((original, entry.item.account))
        }
        _ => None,
    })
}

/// Only the real local original and the submitting account can establish
/// this link. Run in the transaction that removes the accepted queue row.
pub(crate) fn remember_direct_reply(
    db: &impl ConnectionTrait,
    id: OutboxId,
) -> Result<(), StorageError> {
    use crate::entity::reply_delivery::{ActiveModel, Entity};
    if let Some((original, sender)) = direct_reply(db, id)?
        && let Some(owner) = crate::messages::location(db, original)?
        && owner.account != sender
    {
        Entity::insert(ActiveModel {
            id: Set(id.get()),
            message_id: Set(original.get()),
            account_id: Set(sender.get()),
        })
        .exec(db)
        .map_err(backend)?;
    }
    Ok(())
}

pub(crate) fn sent_elsewhere(
    db: &DatabaseConnection,
    original: MessageId,
) -> Result<Vec<OutboxId>, StorageError> {
    use crate::entity::reply_delivery::{Column, Entity};
    Ok(Entity::find()
        .filter(Column::MessageId.eq(original.get()))
        .order_by_asc(Column::Id)
        .all(db)
        .map_err(backend)?
        .into_iter()
        .map(|row| OutboxId::new(row.id))
        .collect())
}

pub(crate) fn delete(db: &impl ConnectionTrait, id: OutboxId) -> Result<bool, StorageError> {
    let deleted = outbox::Entity::delete_by_id(id.get())
        .exec(db)
        .map_err(backend)?;
    Ok(deleted.rows_affected > 0)
}
