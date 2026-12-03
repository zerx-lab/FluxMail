//! The outbox: messages waiting to be sent or stored as drafts, with the raw
//! MIME they go out as.

use fluxmail_engine::{
    DsnNotify, DsnRequest, DsnReturn, Envelope, NewOutbox, OutboxEntry, OutboxPhase, Schedule,
    StorageError, StoredPart,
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
use crate::entity::{account, outbox};

/// The envelope and engine-only checkpoints, kept together in one JSON value.
#[derive(Serialize, Deserialize)]
struct EnvelopeRow {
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
) -> Result<String, StorageError> {
    encode(&EnvelopeRow {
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
    fn into_entry(self) -> Result<OutboxEntry, StorageError> {
        let mut envelope: EnvelopeRow = decode(&self.envelope)?;
        Ok(OutboxEntry {
            item: {
                let (undo, scheduled) = envelope.phase.show(envelope.schedule);
                OutboxItem {
                    id: OutboxId::new(self.id),
                    compose: compose_from_db(self.compose),
                    account: AccountId::new(self.account_id),
                    kind: decode(&self.kind)?,
                    subject: self.subject,
                    to: decode(&self.recipients)?,
                    queued_at: self.queued_at,
                    state: decode(&self.state)?,
                    undo,
                    scheduled,
                }
            },
            receipt_for: envelope.receipt_for,
            schedule: envelope.schedule,
            phase: std::mem::take(&mut envelope.phase),
            envelope: envelope.into_envelope(),
            replaces: self.replaces.map(MessageId::new),
            reply_of: self.reply_of.map(MessageId::new),
            forward_of: self.forward_of.map(MessageId::new),
            attempts: self.attempts,
        })
    }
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
) -> Result<OutboxEntry, StorageError> {
    write(db, |txn| {
        let known = account::Entity::find_by_id(new.account.get())
            .one(txn)
            .map_err(backend)?;
        if known.is_none() {
            return Err(StorageError::backend(Refused("no such account")));
        }
        let envelope = envelope_text(new.envelope, new.receipt_for, new.phase, new.schedule)?;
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
        Row {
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
        .into_entry()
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
    query
        .order_by_asc(outbox::Column::QueuedAt)
        .order_by_asc(outbox::Column::Id)
        .into_model::<Row>()
        .all(db)
        .map_err(backend)?
        .into_iter()
        .map(Row::into_entry)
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
        .map(Row::into_entry)
        .transpose()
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
        if let Some(phase) = phase {
            let mut envelope: EnvelopeRow = decode(&row.envelope)?;
            if *phase != envelope.phase {
                envelope.phase = phase.clone();
                envelope_text = Some(encode(&envelope)?);
            }
        }
        if state_text.is_none() && envelope_text.is_none() {
            return row.into_entry().map(Some);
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
        .into_entry()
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
            return row.into_entry().map(Some);
        }
        recipients.clone_into(&mut envelope.recipients);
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
        .into_entry()
        .map(Some)
    })
}

pub(crate) fn delete(db: &impl ConnectionTrait, id: OutboxId) -> Result<bool, StorageError> {
    let deleted = outbox::Entity::delete_by_id(id.get())
        .exec(db)
        .map_err(backend)?;
    Ok(deleted.rows_affected > 0)
}
