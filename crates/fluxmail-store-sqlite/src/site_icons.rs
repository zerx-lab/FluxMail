//! What was last found of each sender domain's website icon (the site
//! icons of the [`Storage`](fluxmail_engine::Storage) impl).

use fluxmail_engine::{SiteIconRecord, StorageError};
use fluxmail_proto::{Bytes, DomainPictures, SiteIcon};
use sea_orm::sea_query::OnConflict;
use sea_orm::{ConnectionTrait, DatabaseConnection, EntityTrait, QueryOrder, Set};

use crate::convert::{decode, encode};
use crate::db::{backend, column, query};
use crate::entity::site_icon;

fn record(row: site_icon::Model) -> SiteIconRecord {
    let icon = match (row.media_type, row.data) {
        (Some(media_type), Some(data)) => Some(SiteIcon {
            media_type,
            data: Bytes(data),
        }),
        _ => None,
    };
    SiteIconRecord {
        domain: row.domain,
        icon,
        checked_at: row.checked_at,
    }
}

pub(crate) fn list(db: &impl ConnectionTrait) -> Result<Vec<SiteIconRecord>, StorageError> {
    Ok(site_icon::Entity::find()
        .order_by_asc(site_icon::Column::Domain)
        .all(db)
        .map_err(backend)?
        .into_iter()
        .map(record)
        .collect())
}

pub(crate) fn pictures(
    db: &impl ConnectionTrait,
    domains: &[String],
) -> Result<Vec<DomainPictures>, StorageError> {
    let rows = query(
        db,
        "SELECT d.value AS domain, l.logo, i.media_type, i.data
         FROM json_each(?) d
         LEFT JOIN sender_logos l ON l.domain = d.value
         LEFT JOIN site_icons i ON i.domain = d.value
         ORDER BY d.key",
        vec![encode(&domains)?.into()],
    )?;
    rows.iter()
        .map(|row| {
            let logo: Option<String> = column(row, "logo")?;
            let media_type: Option<String> = column(row, "media_type")?;
            let data: Option<Vec<u8>> = column(row, "data")?;
            Ok(DomainPictures {
                domain: column(row, "domain")?,
                logo: logo.as_deref().map(decode).transpose()?,
                icon: media_type.zip(data).map(|(media_type, data)| SiteIcon {
                    media_type,
                    data: Bytes(data),
                }),
            })
        })
        .collect()
}

pub(crate) fn get(
    db: &impl ConnectionTrait,
    domain: &str,
) -> Result<Option<SiteIconRecord>, StorageError> {
    Ok(site_icon::Entity::find_by_id(domain.to_owned())
        .one(db)
        .map_err(backend)?
        .map(record))
}

pub(crate) fn put(db: &DatabaseConnection, record: &SiteIconRecord) -> Result<(), StorageError> {
    let (media_type, data) = match &record.icon {
        Some(icon) => (Some(icon.media_type.clone()), Some(icon.data.0.clone())),
        None => (None, None),
    };
    site_icon::Entity::insert(site_icon::ActiveModel {
        domain: Set(record.domain.clone()),
        media_type: Set(media_type),
        data: Set(data),
        checked_at: Set(record.checked_at),
    })
    .on_conflict(
        OnConflict::column(site_icon::Column::Domain)
            .update_columns([
                site_icon::Column::MediaType,
                site_icon::Column::Data,
                site_icon::Column::CheckedAt,
            ])
            .to_owned(),
    )
    .exec_without_returning(db)
    .map_err(backend)?;
    Ok(())
}
