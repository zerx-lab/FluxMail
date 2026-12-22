//! The S/MIME trust of the [`Storage`](fluxmail_engine::Storage) impl: the
//! certificate authorities a person added and the certificates they trust
//! for one address each, and the LDAP directories they search.

use fluxmail_engine::{Authority, DirectoryFields, StorageError, StoredSmimeTrust};
use fluxmail_proto::{
    CertificateInfo, Directory, DirectoryId, DirectorySearch, KeyId, TrustedCertificate,
};
use sea_orm::sea_query::OnConflict;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseConnection, EntityTrait, QueryFilter,
    QueryOrder, Set,
};

use crate::convert::{decode, encode};
use crate::db::backend;
use crate::entity::{directory, smime_authority, smime_trust};

pub(crate) fn read(db: &impl ConnectionTrait) -> Result<StoredSmimeTrust, StorageError> {
    let authorities = smime_authority::Entity::find()
        .order_by_asc(smime_authority::Column::Id)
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
                    public_key_sha256: None,
                },
            })
        })
        .collect::<Result<_, StorageError>>()?;
    let certificates = smime_trust::Entity::find()
        .order_by_asc(smime_trust::Column::Id)
        .all(db)
        .map_err(backend)?
        .into_iter()
        .map(|row| TrustedCertificate {
            fingerprint: row.fingerprint,
            address: row.address,
        })
        .collect();
    Ok(StoredSmimeTrust {
        authorities,
        certificates,
    })
}

pub(crate) fn put_authority(
    db: &DatabaseConnection,
    authority: &Authority,
) -> Result<(), StorageError> {
    let info = &authority.info;
    // An authority already held keeps its row, so its place in the order.
    smime_authority::Entity::insert(smime_authority::ActiveModel {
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
        OnConflict::column(smime_authority::Column::Sha256)
            .update_columns([
                smime_authority::Column::Der,
                smime_authority::Column::Subject,
                smime_authority::Column::Issuer,
                smime_authority::Column::NotBefore,
                smime_authority::Column::NotAfter,
                smime_authority::Column::Names,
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
    let deleted = smime_authority::Entity::delete_many()
        .filter(smime_authority::Column::Sha256.eq(sha256.to_uppercase()))
        .exec(db)
        .map_err(backend)?;
    Ok(deleted.rows_affected > 0)
}

pub(crate) fn put_trust(
    db: &DatabaseConnection,
    trust: &TrustedCertificate,
) -> Result<(), StorageError> {
    smime_trust::Entity::insert(smime_trust::ActiveModel {
        fingerprint: Set(trust.fingerprint.to_uppercase()),
        address: Set(trust.address.to_lowercase()),
        ..Default::default()
    })
    .on_conflict(
        OnConflict::columns([
            smime_trust::Column::Fingerprint,
            smime_trust::Column::Address,
        ])
        .do_nothing()
        .to_owned(),
    )
    .exec_without_returning(db)
    .map_err(backend)?;
    Ok(())
}

pub(crate) fn delete_trust(
    db: &impl ConnectionTrait,
    fingerprint: &str,
    address: &str,
) -> Result<bool, StorageError> {
    let deleted = smime_trust::Entity::delete_many()
        .filter(smime_trust::Column::Fingerprint.eq(fingerprint.to_uppercase()))
        .filter(smime_trust::Column::Address.eq(address.to_lowercase()))
        .exec(db)
        .map_err(backend)?;
    Ok(deleted.rows_affected > 0)
}

fn convert(row: directory::Model) -> Result<Directory, StorageError> {
    Ok(Directory {
        id: DirectoryId::new(row.id),
        name: row.name,
        host: row.host,
        port: row.port,
        security: decode(&row.security)?,
        base_dn: row.base_dn,
        bind_dn: row.bind_dn,
        client_certificate: row.client_certificate.map(KeyId::new),
        search: DirectorySearch {
            result_limit: row
                .result_limit
                .map(u32::try_from)
                .transpose()
                .map_err(StorageError::backend)?,
            filter: row.search_filter,
            attributes: decode(&row.extra_attributes)?,
        },
    })
}

pub(crate) fn directories(db: &impl ConnectionTrait) -> Result<Vec<Directory>, StorageError> {
    directory::Entity::find()
        .order_by_asc(directory::Column::Id)
        .all(db)
        .map_err(backend)?
        .into_iter()
        .map(convert)
        .collect()
}

pub(crate) fn get_directory(
    db: &impl ConnectionTrait,
    id: DirectoryId,
) -> Result<Option<Directory>, StorageError> {
    directory::Entity::find_by_id(id.get())
        .one(db)
        .map_err(backend)?
        .map(convert)
        .transpose()
}

pub(crate) fn insert_directory(
    db: &DatabaseConnection,
    fields: &DirectoryFields,
) -> Result<Directory, StorageError> {
    let row = directory::ActiveModel {
        name: Set(fields.name.clone()),
        host: Set(fields.host.clone()),
        port: Set(fields.port),
        security: Set(encode(&fields.security)?),
        base_dn: Set(fields.base_dn.clone()),
        bind_dn: Set(fields.bind_dn.clone()),
        client_certificate: Set(fields.client_certificate.map(KeyId::get)),
        result_limit: Set(fields.search.result_limit.map(i64::from)),
        search_filter: Set(fields.search.filter.clone()),
        extra_attributes: Set(encode(&fields.search.attributes)?),
        ..Default::default()
    }
    .insert(db)
    .map_err(backend)?;
    convert(row)
}

pub(crate) fn delete_directory(
    db: &impl ConnectionTrait,
    id: DirectoryId,
) -> Result<bool, StorageError> {
    let deleted = directory::Entity::delete_by_id(id.get())
        .exec(db)
        .map_err(backend)?;
    Ok(deleted.rows_affected > 0)
}
