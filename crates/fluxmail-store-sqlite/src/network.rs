//! The network settings of the [`Storage`](fluxmail_engine::Storage) impl:
//! the proxy, the certificate authorities a person added and the pins. The
//! proxy's password is not here; the secret store keeps it.

use fluxmail_engine::{Authority, StorageError, StoredNetwork};
use fluxmail_proto::{CertificateInfo, CertificatePin, Proxy};
use sea_orm::sea_query::OnConflict;
use sea_orm::{
    ColumnTrait, ConnectionTrait, DatabaseConnection, EntityTrait, QueryFilter, QueryOrder, Set,
};

use crate::convert::{decode, encode};
use crate::db::backend;
use crate::entity::{certificate_pin, proxy, trusted_authority};

/// The only row of `proxy`.
const PROXY_ROW: i64 = 1;

pub(crate) fn read(db: &impl ConnectionTrait) -> Result<StoredNetwork, StorageError> {
    let proxy = proxy::Entity::find_by_id(PROXY_ROW)
        .one(db)
        .map_err(backend)?
        .map(|row| {
            Ok::<_, StorageError>(Proxy {
                kind: decode(&row.kind)?,
                host: row.host,
                port: row.port,
                username: row.username,
            })
        })
        .transpose()?;
    let authorities = trusted_authority::Entity::find()
        .order_by_asc(trusted_authority::Column::Id)
        .all(db)
        .map_err(backend)?
        .into_iter()
        .map(|row| {
            Ok(Authority {
                der: row.der,
                info: CertificateInfo {
                    sha256: row.sha256,
                    subject: row.subject,
                    issuer: row.issuer,
                    not_before: row.not_before,
                    not_after: row.not_after,
                    names: decode(&row.names)?,
                },
            })
        })
        .collect::<Result<_, StorageError>>()?;
    let pins = certificate_pin::Entity::find()
        .order_by_asc(certificate_pin::Column::Id)
        .all(db)
        .map_err(backend)?
        .into_iter()
        .map(|row| CertificatePin {
            host: row.host,
            port: row.port,
            sha256: row.sha256,
        })
        .collect();
    Ok(StoredNetwork {
        proxy,
        authorities,
        pins,
    })
}

pub(crate) fn set_proxy(
    db: &DatabaseConnection,
    wanted: Option<&Proxy>,
) -> Result<(), StorageError> {
    let Some(wanted) = wanted else {
        proxy::Entity::delete_by_id(PROXY_ROW)
            .exec(db)
            .map_err(backend)?;
        return Ok(());
    };
    proxy::Entity::insert(proxy::ActiveModel {
        id: Set(PROXY_ROW),
        kind: Set(encode(&wanted.kind)?),
        host: Set(wanted.host.clone()),
        port: Set(wanted.port),
        username: Set(wanted.username.clone()),
    })
    .on_conflict(
        OnConflict::column(proxy::Column::Id)
            .update_columns([
                proxy::Column::Kind,
                proxy::Column::Host,
                proxy::Column::Port,
                proxy::Column::Username,
            ])
            .to_owned(),
    )
    .exec_without_returning(db)
    .map_err(backend)?;
    Ok(())
}

pub(crate) fn put_authority(
    db: &DatabaseConnection,
    authority: &Authority,
) -> Result<(), StorageError> {
    let info = &authority.info;
    // An authority already held keeps its row, so its place in the order.
    trusted_authority::Entity::insert(trusted_authority::ActiveModel {
        sha256: Set(info.sha256.to_uppercase()),
        der: Set(authority.der.clone()),
        subject: Set(info.subject.clone()),
        issuer: Set(info.issuer.clone()),
        not_before: Set(info.not_before),
        not_after: Set(info.not_after),
        names: Set(encode(&info.names)?),
        ..Default::default()
    })
    .on_conflict(
        OnConflict::column(trusted_authority::Column::Sha256)
            .update_columns([
                trusted_authority::Column::Der,
                trusted_authority::Column::Subject,
                trusted_authority::Column::Issuer,
                trusted_authority::Column::NotBefore,
                trusted_authority::Column::NotAfter,
                trusted_authority::Column::Names,
            ])
            .to_owned(),
    )
    .exec_without_returning(db)
    .map_err(backend)?;
    Ok(())
}

pub(crate) fn delete_authority(
    db: &impl ConnectionTrait,
    sha256: &str,
) -> Result<bool, StorageError> {
    let deleted = trusted_authority::Entity::delete_many()
        .filter(trusted_authority::Column::Sha256.eq(sha256.to_uppercase()))
        .exec(db)
        .map_err(backend)?;
    Ok(deleted.rows_affected > 0)
}

pub(crate) fn put_pin(db: &DatabaseConnection, pin: &CertificatePin) -> Result<(), StorageError> {
    // A server pinned again keeps its row, so its place in the order.
    certificate_pin::Entity::insert(certificate_pin::ActiveModel {
        host: Set(pin.host.clone()),
        port: Set(pin.port),
        sha256: Set(pin.sha256.to_uppercase()),
        ..Default::default()
    })
    .on_conflict(
        OnConflict::columns([certificate_pin::Column::Host, certificate_pin::Column::Port])
            .update_column(certificate_pin::Column::Sha256)
            .to_owned(),
    )
    .exec_without_returning(db)
    .map_err(backend)?;
    Ok(())
}

pub(crate) fn delete_pin(
    db: &impl ConnectionTrait,
    host: &str,
    port: u16,
) -> Result<bool, StorageError> {
    let deleted = certificate_pin::Entity::delete_many()
        .filter(certificate_pin::Column::Host.eq(host))
        .filter(certificate_pin::Column::Port.eq(port))
        .exec(db)
        .map_err(backend)?;
    Ok(deleted.rows_affected > 0)
}
