//! The uids storage hands out itself, for messages a server does not number
//! (JMAP, Graph, POP3, local mailboxes) and for messages waiting for a
//! server's answer.
//!
//! Settled messages count up from the highest settled uid. Pending ones take
//! placeholders counting down from the top of the range, so the two never
//! meet in practice and a placeholder can be told from a real uid.

use fluxmail_engine::{StorageError, Uid};
use fluxmail_proto::MailboxId;
use sea_orm::{ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter, QueryOrder, QuerySelect};

use crate::convert::Refused;
use crate::db::backend;
use crate::entity::message;

/// The next uid above every settled message's, counting from `top` when it
/// holds the last uid handed out (so a batch asks the database once).
pub(crate) fn ascending(
    db: &impl ConnectionTrait,
    mailbox: MailboxId,
    top: &mut Option<Uid>,
) -> Result<Uid, StorageError> {
    let current = match *top {
        Some(top) => top,
        None => message::Entity::find()
            .select_only()
            .column(message::Column::Uid)
            .filter(message::Column::MailboxId.eq(mailbox.get()))
            .filter(message::Column::Pending.eq(false))
            .order_by_desc(message::Column::Uid)
            .limit(1)
            .into_tuple::<Uid>()
            .one(db)
            .map_err(backend)?
            .unwrap_or(0),
    };
    let next = current
        .checked_add(1)
        .ok_or_else(|| StorageError::backend(Refused("the mailbox has no free uid left")))?;
    *top = Some(next);
    Ok(next)
}

/// The next placeholder uid for a pending message: below every one given,
/// counting from `bottom` when it holds the last one handed out.
pub(crate) fn placeholder(
    db: &impl ConnectionTrait,
    mailbox: MailboxId,
    bottom: &mut Option<Uid>,
) -> Result<Uid, StorageError> {
    let lowest = match *bottom {
        Some(bottom) => Some(bottom),
        None => message::Entity::find()
            .select_only()
            .column(message::Column::Uid)
            .filter(message::Column::MailboxId.eq(mailbox.get()))
            .filter(message::Column::Pending.eq(true))
            .order_by_asc(message::Column::Uid)
            .limit(1)
            .into_tuple::<Uid>()
            .one(db)
            .map_err(backend)?,
    };
    let next = match lowest {
        None => Uid::MAX,
        Some(lowest) => lowest.checked_sub(1).ok_or_else(|| {
            StorageError::backend(Refused("the mailbox has no free placeholder uid left"))
        })?,
    };
    *bottom = Some(next);
    Ok(next)
}
