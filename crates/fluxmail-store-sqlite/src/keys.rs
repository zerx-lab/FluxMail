//! Keys and certificates (public material and metadata; secret parts live in
//! the secret store) and what accounts learned from `Autocrypt` headers.

use fluxmail_engine::{AutocryptPeer, HeldKey, NewKey, StorageError};
use fluxmail_proto::{AccountId, CryptoScheme, KeyId, KeyInfo, KeyVerification};
use sea_orm::sea_query::{Expr, OnConflict};
use sea_orm::{
    ActiveModelTrait, ActiveValue, ColumnTrait, ConnectionTrait, DatabaseConnection, EntityTrait,
    QueryFilter, QueryOrder, Set,
};

use crate::convert::{Refused, decode, encode};
use crate::db::{backend, write};
use crate::entity::{account, autocrypt_peer, key};

fn convert(row: key::Model) -> Result<HeldKey, StorageError> {
    Ok(HeldKey {
        info: KeyInfo {
            id: KeyId::new(row.id),
            scheme: decode(&row.scheme)?,
            fingerprint: row.fingerprint,
            addresses: decode(&row.addresses)?,
            names: decode(&row.names)?,
            secret: row.secret,
            account: row.account_id.map(AccountId::new),
            created: row.created,
            expires: row.expires,
            origin: decode(&row.origin)?,
            protected: row.protected,
            pending: row.pending,
            verification: row.verified_at.map_or(KeyVerification::Unverified, |at| {
                KeyVerification::Verified { at }
            }),
            revoked: row.revoked,
        },
        public: row.public,
    })
}

pub(crate) fn list(db: &impl ConnectionTrait) -> Result<Vec<KeyInfo>, StorageError> {
    key::Entity::find()
        .order_by_asc(key::Column::Id)
        .all(db)
        .map_err(backend)?
        .into_iter()
        .map(|row| convert(row).map(|held| held.info))
        .collect()
}

pub(crate) fn get(db: &impl ConnectionTrait, id: KeyId) -> Result<Option<HeldKey>, StorageError> {
    key::Entity::find_by_id(id.get())
        .one(db)
        .map_err(backend)?
        .map(convert)
        .transpose()
}

pub(crate) fn by_fingerprint(
    db: &impl ConnectionTrait,
    scheme: CryptoScheme,
    fingerprint: &str,
) -> Result<Option<HeldKey>, StorageError> {
    key::Entity::find()
        .filter(key::Column::Scheme.eq(encode(&scheme)?))
        .filter(key::Column::Fingerprint.eq(fingerprint.to_uppercase()))
        .one(db)
        .map_err(backend)?
        .map(convert)
        .transpose()
}

pub(crate) fn for_address(
    db: &impl ConnectionTrait,
    address: &str,
    scheme: Option<CryptoScheme>,
) -> Result<Vec<HeldKey>, StorageError> {
    let mut query = key::Entity::find().filter(Expr::cust_with_values(
        "EXISTS (SELECT 1 FROM json_each(keys.addresses) WHERE value = ?)",
        [address.to_lowercase()],
    ));
    if let Some(scheme) = scheme {
        query = query.filter(key::Column::Scheme.eq(encode(&scheme)?));
    }
    query
        .order_by_desc(key::Column::Secret)
        .order_by_asc(key::Column::Id)
        .all(db)
        .map_err(backend)?
        .into_iter()
        .map(convert)
        .collect()
}

/// A [`NewKey`] normalized the way the table keeps it: uppercase
/// fingerprint, lowercase addresses.
struct Normalized<'a> {
    new: &'a NewKey,
    fingerprint: String,
    addresses: Vec<String>,
}

impl<'a> Normalized<'a> {
    fn of(new: &'a NewKey) -> Self {
        Self {
            new,
            fingerprint: new.fingerprint.to_uppercase(),
            addresses: new
                .addresses
                .iter()
                .map(|address| address.to_lowercase())
                .collect(),
        }
    }

    /// The key as stored under `id`; the person's verdict is not part of a
    /// [`NewKey`] and stays what it was.
    fn held(&self, id: KeyId, verification: KeyVerification) -> HeldKey {
        HeldKey {
            info: KeyInfo {
                id,
                scheme: self.new.scheme,
                fingerprint: self.fingerprint.clone(),
                addresses: self.addresses.clone(),
                names: self.new.names.clone(),
                secret: self.new.secret,
                account: self.new.account,
                created: self.new.created,
                expires: self.new.expires,
                origin: self.new.origin,
                protected: self.new.protected,
                pending: self.new.pending,
                verification,
                revoked: self.new.revoked,
            },
            public: self.new.public.clone(),
        }
    }

    fn row(&self) -> Result<key::ActiveModel, StorageError> {
        Ok(key::ActiveModel {
            id: ActiveValue::NotSet,
            scheme: Set(encode(&self.new.scheme)?),
            fingerprint: Set(self.fingerprint.clone()),
            addresses: Set(encode(&self.addresses)?),
            names: Set(encode(&self.new.names)?),
            secret: Set(self.new.secret),
            account_id: Set(self.new.account.map(AccountId::get)),
            created: Set(self.new.created),
            expires: Set(self.new.expires),
            origin: Set(encode(&self.new.origin)?),
            public: Set(self.new.public.clone()),
            protected: Set(self.new.protected),
            pending: Set(self.new.pending),
            verified_at: ActiveValue::NotSet,
            revoked: Set(self.new.revoked),
        })
    }

    /// Fails when the account that owns the key is unknown.
    fn check_owner(&self, db: &impl ConnectionTrait) -> Result<(), StorageError> {
        if let Some(owner) = self.new.account {
            let known = account::Entity::find_by_id(owner.get())
                .one(db)
                .map_err(backend)?;
            if known.is_none() {
                return Err(StorageError::backend(Refused("no such account")));
            }
        }
        Ok(())
    }

    /// Overwrites the row `id` with this key.
    fn update(&self, db: &impl ConnectionTrait, id: KeyId) -> Result<(), StorageError> {
        key::Entity::update_many()
            .set(self.row()?)
            .filter(key::Column::Id.eq(id.get()))
            .exec(db)
            .map_err(backend)?;
        Ok(())
    }
}

pub(crate) fn put(db: &DatabaseConnection, new: NewKey) -> Result<HeldKey, StorageError> {
    write(db, |txn| {
        let wanted = Normalized::of(&new);
        wanted.check_owner(txn)?;
        match by_fingerprint(txn, new.scheme, &wanted.fingerprint)? {
            Some(held) => {
                let next = wanted.held(held.info.id, held.info.verification);
                if next == held {
                    return Ok(held);
                }
                wanted.update(txn, held.info.id)?;
                Ok(next)
            }
            None => {
                let inserted = wanted.row()?.insert(txn).map_err(backend)?;
                Ok(wanted.held(KeyId::new(inserted.id), KeyVerification::Unverified))
            }
        }
    })
}

pub(crate) fn replace(
    db: &DatabaseConnection,
    id: KeyId,
    new: NewKey,
) -> Result<Option<HeldKey>, StorageError> {
    write(db, |txn| {
        let Some(current) = get(txn, id)? else {
            return Ok(None);
        };
        let wanted = Normalized::of(&new);
        wanted.check_owner(txn)?;
        let taken = by_fingerprint(txn, new.scheme, &wanted.fingerprint)?;
        if taken.is_some_and(|other| other.info.id != id) {
            return Err(StorageError::Duplicate);
        }
        wanted.update(txn, id)?;
        Ok(Some(wanted.held(id, current.info.verification)))
    })
}

pub(crate) fn delete(db: &impl ConnectionTrait, id: KeyId) -> Result<bool, StorageError> {
    // The peers' references go with it (`ON DELETE SET NULL`).
    let deleted = key::Entity::delete_by_id(id.get())
        .exec(db)
        .map_err(backend)?;
    Ok(deleted.rows_affected > 0)
}

/// Records when the person verified the key, or that they did not.
pub(crate) fn set_verified(
    db: &DatabaseConnection,
    id: KeyId,
    verified_at: Option<i64>,
) -> Result<Option<HeldKey>, StorageError> {
    write(db, |txn| {
        key::Entity::update_many()
            .col_expr(key::Column::VerifiedAt, Expr::value(verified_at))
            .filter(key::Column::Id.eq(id.get()))
            .exec(txn)
            .map_err(backend)?;
        get(txn, id)
    })
}

/// Whether the account's own `Autocrypt` header asks for mutual encryption.
pub(crate) fn prefers_encryption(
    db: &impl ConnectionTrait,
    account: AccountId,
) -> Result<bool, StorageError> {
    Ok(account::Entity::find_by_id(account.get())
        .one(db)
        .map_err(backend)?
        .is_some_and(|row| row.autocrypt_prefer_encrypt))
}

/// `Ok(false)` when there is no such account.
pub(crate) fn set_prefers_encryption(
    db: &DatabaseConnection,
    account: AccountId,
    prefer: bool,
) -> Result<bool, StorageError> {
    let updated = account::Entity::update_many()
        .col_expr(account::Column::AutocryptPreferEncrypt, Expr::value(prefer))
        .filter(account::Column::Id.eq(account.get()))
        .exec(db)
        .map_err(backend)?;
    Ok(updated.rows_affected > 0)
}

fn peer(row: autocrypt_peer::Model) -> AutocryptPeer {
    AutocryptPeer {
        account: AccountId::new(row.account_id),
        address: row.address,
        key: row.key_id.map(KeyId::new),
        last_seen: row.last_seen,
        autocrypt_timestamp: row.autocrypt_timestamp,
        prefer_encrypt: row.prefer_encrypt,
        gossip_key: row.gossip_key_id.map(KeyId::new),
        gossip_timestamp: row.gossip_timestamp,
    }
}

pub(crate) fn get_peer(
    db: &impl ConnectionTrait,
    account: AccountId,
    address: &str,
) -> Result<Option<AutocryptPeer>, StorageError> {
    Ok(
        autocrypt_peer::Entity::find_by_id((account.get(), address.to_lowercase()))
            .one(db)
            .map_err(backend)?
            .map(peer),
    )
}

pub(crate) fn put_peer(
    db: &DatabaseConnection,
    wanted: &AutocryptPeer,
) -> Result<(), StorageError> {
    write(db, |txn| {
        let known = account::Entity::find_by_id(wanted.account.get())
            .one(txn)
            .map_err(backend)?;
        if known.is_none() {
            return Err(StorageError::backend(Refused("no such account")));
        }
        for held in [wanted.key, wanted.gossip_key].into_iter().flatten() {
            if get(txn, held)?.is_none() {
                return Err(StorageError::backend(Refused("no such key")));
            }
        }
        let mut wanted = wanted.clone();
        wanted.address = wanted.address.to_lowercase();
        if get_peer(txn, wanted.account, &wanted.address)?.as_ref() == Some(&wanted) {
            return Ok(());
        }
        autocrypt_peer::Entity::insert(autocrypt_peer::ActiveModel {
            account_id: Set(wanted.account.get()),
            address: Set(wanted.address.clone()),
            key_id: Set(wanted.key.map(KeyId::get)),
            last_seen: Set(wanted.last_seen),
            autocrypt_timestamp: Set(wanted.autocrypt_timestamp),
            prefer_encrypt: Set(wanted.prefer_encrypt),
            gossip_key_id: Set(wanted.gossip_key.map(KeyId::get)),
            gossip_timestamp: Set(wanted.gossip_timestamp),
        })
        .on_conflict(
            OnConflict::columns([
                autocrypt_peer::Column::AccountId,
                autocrypt_peer::Column::Address,
            ])
            .update_columns([
                autocrypt_peer::Column::KeyId,
                autocrypt_peer::Column::LastSeen,
                autocrypt_peer::Column::AutocryptTimestamp,
                autocrypt_peer::Column::PreferEncrypt,
                autocrypt_peer::Column::GossipKeyId,
                autocrypt_peer::Column::GossipTimestamp,
            ])
            .to_owned(),
        )
        .exec_without_returning(txn)
        .map_err(backend)?;
        Ok(())
    })
}
