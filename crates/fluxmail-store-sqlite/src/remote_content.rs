//! The remote content rules of the [`Storage`](fluxmail_engine::Storage)
//! impl: the senders and domains whose messages may load their remote
//! content.

use fluxmail_engine::StorageError;
use fluxmail_proto::RemoteContentRule;
use sea_orm::sea_query::OnConflict;
use sea_orm::{ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter, Set};

use crate::convert::Unrecognized;
use crate::db::backend;
use crate::entity::remote_content_rule::{self as rule_table, DOMAIN, SENDER};

fn parts(rule: &RemoteContentRule) -> (&'static str, String) {
    match rule {
        RemoteContentRule::Sender(address) => (SENDER, address.to_lowercase()),
        RemoteContentRule::Domain(domain) => (DOMAIN, domain.to_lowercase()),
    }
}

pub(crate) fn read(db: &impl ConnectionTrait) -> Result<Vec<RemoteContentRule>, StorageError> {
    let mut rules = rule_table::Entity::find()
        .all(db)
        .map_err(backend)?
        .into_iter()
        .map(|row| match row.kind.as_str() {
            SENDER => Ok(RemoteContentRule::Sender(row.value)),
            DOMAIN => Ok(RemoteContentRule::Domain(row.value)),
            _ => Err(StorageError::backend(Unrecognized {
                what: "remote content rule kind",
                value: row.kind,
            })),
        })
        .collect::<Result<Vec<_>, StorageError>>()?;
    rules.sort();
    Ok(rules)
}

pub(crate) fn put(
    db: &impl ConnectionTrait,
    rule: &RemoteContentRule,
) -> Result<bool, StorageError> {
    let (kind, value) = parts(rule);
    let inserted = rule_table::Entity::insert(rule_table::ActiveModel {
        kind: Set(kind.to_owned()),
        value: Set(value),
    })
    .on_conflict(
        OnConflict::columns([rule_table::Column::Kind, rule_table::Column::Value])
            .do_nothing()
            .to_owned(),
    )
    .exec_without_returning(db)
    .map_err(backend)?;
    Ok(inserted > 0)
}

pub(crate) fn delete(
    db: &impl ConnectionTrait,
    rule: &RemoteContentRule,
) -> Result<bool, StorageError> {
    let (kind, value) = parts(rule);
    let deleted = rule_table::Entity::delete_many()
        .filter(rule_table::Column::Kind.eq(kind))
        .filter(rule_table::Column::Value.eq(value))
        .exec(db)
        .map_err(backend)?;
    Ok(deleted.rows_affected > 0)
}
