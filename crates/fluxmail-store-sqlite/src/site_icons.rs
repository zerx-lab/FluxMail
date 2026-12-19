//! What was last found of each sender domain's website icon (the site
//! icons of the [`Storage`](fluxmail_engine::Storage) impl).

use fluxmail_engine::{SiteIconRecord, StorageError};
use fluxmail_proto::{Bytes, SiteIcon};
use sea_orm::sea_query::OnConflict;
use sea_orm::{ConnectionTrait, DatabaseConnection, EntityTrait, QueryOrder, Set};

use crate::db::backend;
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
