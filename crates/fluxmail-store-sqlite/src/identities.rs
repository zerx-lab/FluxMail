//! Identities: the names and addresses an account sends as. Exactly one per
//! account is the default; the writes below keep it so, inside one
//! transaction each.

use fluxmail_engine::StorageError;
use fluxmail_proto::{AccountId, Identity, IdentityFields, IdentityId, SignaturePosition};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseConnection, EntityTrait, QueryFilter,
    QueryOrder, Set,
};

use crate::convert::{Refused, address};
use crate::db::{backend, exec, write};
use crate::entity::{account, identity};

fn convert(row: identity::Model) -> Result<Identity, StorageError> {
    Ok(Identity {
        id: IdentityId::new(row.id),
        account: AccountId::new(row.account_id),
        name: row.name,
        address: address(&row.address)?,
        reply_to: row.reply_to.as_deref().map(address).transpose()?,
        signature: row.signature,
        signature_html: row.signature_html,
        is_default: row.is_default,
        remote_id: row.remote_id,
        signature_position: position_of(row.signature_position),
    })
}

/// How `identities.signature_position` stores where a signature goes.
fn position_code(position: SignaturePosition) -> i64 {
    match position {
        SignaturePosition::Below => 0,
        SignaturePosition::Above => 1,
    }
}

fn position_of(code: i64) -> SignaturePosition {
    if code == 1 {
        SignaturePosition::Above
    } else {
        SignaturePosition::Below
    }
}

pub(crate) fn list(
    db: &impl ConnectionTrait,
    account: Option<AccountId>,
) -> Result<Vec<Identity>, StorageError> {
    let mut query = identity::Entity::find();
    if let Some(account) = account {
        query = query.filter(identity::Column::AccountId.eq(account.get()));
    }
    query
        .order_by_asc(identity::Column::AccountId)
        .order_by_asc(identity::Column::Id)
        .all(db)
        .map_err(backend)?
        .into_iter()
        .map(convert)
        .collect()
}

pub(crate) fn get(
    db: &impl ConnectionTrait,
    id: IdentityId,
) -> Result<Option<Identity>, StorageError> {
    identity::Entity::find_by_id(id.get())
        .one(db)
        .map_err(backend)?
        .map(convert)
        .transpose()
}

/// Makes every identity of the account but `except` an alias.
fn demote_others(
    db: &impl ConnectionTrait,
    account: i64,
    except: Option<i64>,
) -> Result<(), StorageError> {
    exec(
        db,
        "UPDATE identities SET is_default = 0
         WHERE account_id = ? AND is_default = 1 AND id IS NOT ?",
        vec![account.into(), except.into()],
    )?;
    Ok(())
}

pub(crate) fn insert(
    db: &DatabaseConnection,
    account: AccountId,
    fields: &IdentityFields,
) -> Result<Identity, StorageError> {
    write(db, |txn| {
        let known = account::Entity::find_by_id(account.get())
            .one(txn)
            .map_err(backend)?;
        if known.is_none() {
            return Err(StorageError::backend(Refused("no such account")));
        }
        let first = identity::Entity::find()
            .filter(identity::Column::AccountId.eq(account.get()))
            .one(txn)
            .map_err(backend)?
            .is_none();
        let is_default = first || fields.is_default;
        if is_default {
            demote_others(txn, account.get(), None)?;
        }
        let row = identity::ActiveModel {
            account_id: Set(account.get()),
            name: Set(fields.name.clone()),
            address: Set(fields.address.as_str().to_owned()),
            reply_to: Set(fields
                .reply_to
                .as_ref()
                .map(|reply| reply.as_str().to_owned())),
            signature: Set(fields.signature.clone()),
            signature_html: Set(fields.signature_html.clone()),
            is_default: Set(is_default),
            signature_position: Set(position_code(fields.signature_position)),
            ..Default::default()
        }
        .insert(txn)
        .map_err(backend)?;
        convert(row)
    })
}

pub(crate) fn update(
    db: &DatabaseConnection,
    id: IdentityId,
    fields: &IdentityFields,
) -> Result<Option<Identity>, StorageError> {
    write(db, |txn| {
        let Some(current) = get(txn, id)? else {
            return Ok(None);
        };
        let next = Identity {
            id,
            account: current.account,
            name: fields.name.clone(),
            address: fields.address.clone(),
            reply_to: fields.reply_to.clone(),
            signature: fields.signature.clone(),
            signature_html: fields.signature_html.clone(),
            // An account's default stays one until another takes over.
            is_default: fields.is_default || current.is_default,
            remote_id: current.remote_id.clone(),
            signature_position: fields.signature_position,
        };
        if next == current {
            return Ok(Some(next));
        }
        if next.is_default && !current.is_default {
            demote_others(txn, next.account.get(), Some(id.get()))?;
        }
        identity::Entity::update_many()
            .set(identity::ActiveModel {
                name: Set(next.name.clone()),
                address: Set(next.address.as_str().to_owned()),
                reply_to: Set(next
                    .reply_to
                    .as_ref()
                    .map(|reply| reply.as_str().to_owned())),
                signature: Set(next.signature.clone()),
                signature_html: Set(next.signature_html.clone()),
                is_default: Set(next.is_default),
                signature_position: Set(position_code(next.signature_position)),
                ..Default::default()
            })
            .filter(identity::Column::Id.eq(id.get()))
            .exec(txn)
            .map_err(backend)?;
        Ok(Some(next))
    })
}

pub(crate) fn delete(db: &DatabaseConnection, id: IdentityId) -> Result<bool, StorageError> {
    write(db, |txn| {
        let Some(gone) = get(txn, id)? else {
            return Ok(false);
        };
        identity::Entity::delete_by_id(id.get())
            .exec(txn)
            .map_err(backend)?;
        if gone.is_default {
            // The account's oldest remaining identity takes over.
            exec(
                txn,
                "UPDATE identities SET is_default = 1
                 WHERE id = (SELECT MIN(id) FROM identities WHERE account_id = ?)",
                vec![gone.account.get().into()],
            )?;
        }
        Ok(true)
    })
}
