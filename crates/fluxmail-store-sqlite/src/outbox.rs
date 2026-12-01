//! The outbox: messages waiting to be sent or stored as drafts, with the raw
//! MIME they go out as.

use fluxmail_engine::{
    DsnNotify, DsnRequest, DsnReturn, Envelope, NewOutbox, OutboxEntry, StorageError,
};
use fluxmail_proto::{AccountId, ComposeId, MessageId, OutboxId, OutboxItem, OutboxState};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseConnection, EntityTrait,
    FromQueryResult, QueryFilter, QueryOrder, QuerySelect, Select, Set,
};
use serde::{Deserialize, Serialize};

use crate::convert::{Refused, decode, encode};
use crate::db::{backend, write};
use crate::entity::{account, outbox};

/// The envelope as the database keeps it: the engine's type has no
/// serialization of its own.
#[derive(Serialize, Deserialize)]
struct EnvelopeRow {
    from: String,
    recipients: Vec<String>,
    dsn: Option<DsnRow>,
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

fn envelope_text(envelope: &Envelope) -> Result<String, StorageError> {
    encode(&EnvelopeRow {
        from: envelope.from.clone(),
        recipients: envelope.recipients.clone(),
        dsn: envelope.dsn.as_ref().map(|dsn| DsnRow {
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
            envelope_id: dsn.envelope_id.clone(),
        }),
    })
}

fn envelope(text: &str) -> Result<Envelope, StorageError> {
    let row: EnvelopeRow = decode(text)?;
    Ok(Envelope {
        from: row.from,
        recipients: row.recipients,
        dsn: row.dsn.map(|dsn| DsnRequest {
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
    })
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
        Ok(OutboxEntry {
            item: OutboxItem {
                id: OutboxId::new(self.id),
                compose: compose_from_db(self.compose),
                account: AccountId::new(self.account_id),
                kind: decode(&self.kind)?,
                subject: self.subject,
                to: decode(&self.recipients)?,
                queued_at: self.queued_at,
                state: decode(&self.state)?,
            },
            envelope: envelope(&self.envelope)?,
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
        let row = outbox::ActiveModel {
            compose: Set(compose_to_db(new.compose)),
            account_id: Set(new.account.get()),
            kind: Set(encode(&new.kind)?),
            subject: Set(new.subject),
            recipients: Set(encode(&new.to)?),
            envelope: Set(envelope_text(&new.envelope)?),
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

pub(crate) fn set_state(
    db: &DatabaseConnection,
    id: OutboxId,
    state: &OutboxState,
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
        let text = encode(state)?;
        if row.state == text {
            return row.into_entry().map(Some);
        }
        let attempts = row.attempts + u32::from(matches!(state, OutboxState::Working));
        outbox::Entity::update_many()
            .set(outbox::ActiveModel {
                state: Set(text.clone()),
                attempts: Set(attempts),
                ..Default::default()
            })
            .filter(outbox::Column::Id.eq(id.get()))
            .exec(txn)
            .map_err(backend)?;
        Row {
            state: text,
            attempts,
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
