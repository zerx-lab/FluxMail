//! The network settings of the [`Storage`](fluxmail_engine::Storage) impl:
//! the proxy, how it is chosen, the certificate authorities a person added,
//! the pins and the accounts that have a proxy of their own. A proxy's
//! password is not here; the secret store keeps it.

use fluxmail_engine::{Authority, NetworkOptions, StorageError, StoredNetwork};
use fluxmail_proto::{
    AccountId, AccountProxy, CertificateInfo, CertificatePin, PinKind, Proxy, ProxyRoute,
};
use sea_orm::sea_query::OnConflict;
use sea_orm::{
    ColumnTrait, ConnectionTrait, DatabaseConnection, EntityTrait, QueryFilter, QueryOrder, Set,
};

use crate::convert::{decode, encode};
use crate::db::backend;
use crate::entity::{account_proxy, certificate_pin, network_option, proxy, trusted_authority};

/// The only row of `proxy`.
const PROXY_ROW: i64 = 1;

/// The only row of `network_options`.
const OPTIONS_ROW: i64 = 1;

/// How a pin's kind is kept (the column's default is `certificate`).
fn kind_text(kind: PinKind) -> &'static str {
    match kind {
        PinKind::Certificate => "certificate",
        PinKind::PublicKey => "public_key",
    }
}

fn kind_from(text: &str) -> Result<PinKind, StorageError> {
    match text {
        "certificate" => Ok(PinKind::Certificate),
        "public_key" => Ok(PinKind::PublicKey),
        other => Err(StorageError::backend(std::io::Error::other(format!(
            "a pin has the unknown kind {other:?}"
        )))),
    }
}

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
                    public_key_sha256: None,
                },
            })
        })
        .collect::<Result<_, StorageError>>()?;
    let pins = certificate_pin::Entity::find()
        .order_by_asc(certificate_pin::Column::Id)
        .all(db)
        .map_err(backend)?
        .into_iter()
        .map(|row| {
            Ok(CertificatePin {
                host: row.host,
                port: row.port,
                kind: kind_from(&row.kind)?,
                sha256: row.sha256,
            })
        })
        .collect::<Result<_, StorageError>>()?;
    let options = network_option::Entity::find_by_id(OPTIONS_ROW)
        .one(db)
        .map_err(backend)?
        .map(|row| {
            Ok::<_, StorageError>(NetworkOptions {
                mode: decode(&row.mode)?,
                bypass: decode(&row.bypass)?,
                revocation: decode(&row.revocation)?,
            })
        })
        .transpose()?
        .unwrap_or_default();
    let account_proxies = account_proxy::Entity::find()
        .order_by_asc(account_proxy::Column::AccountId)
        .all(db)
        .map_err(backend)?
        .into_iter()
        .map(|row| {
            Ok(AccountProxy {
                account: AccountId::new(row.account_id),
                route: decode(&row.route)?,
            })
        })
        .collect::<Result<_, StorageError>>()?;
    Ok(StoredNetwork {
        proxy,
        options,
        account_proxies,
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
    // A pin kept already keeps its row, so its place in the order.
    certificate_pin::Entity::insert(certificate_pin::ActiveModel {
        host: Set(pin.host.clone()),
        port: Set(pin.port),
        kind: Set(kind_text(pin.kind).to_owned()),
        sha256: Set(pin.sha256.to_uppercase()),
        ..Default::default()
    })
    .on_conflict(
        OnConflict::columns([
            certificate_pin::Column::Host,
            certificate_pin::Column::Port,
            certificate_pin::Column::Kind,
            certificate_pin::Column::Sha256,
        ])
        .do_nothing()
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

pub(crate) fn delete_pin_digest(
    db: &impl ConnectionTrait,
    host: &str,
    port: u16,
    sha256: &str,
) -> Result<bool, StorageError> {
    let deleted = certificate_pin::Entity::delete_many()
        .filter(certificate_pin::Column::Host.eq(host))
        .filter(certificate_pin::Column::Port.eq(port))
        .filter(certificate_pin::Column::Sha256.eq(sha256.to_uppercase()))
        .exec(db)
        .map_err(backend)?;
    Ok(deleted.rows_affected > 0)
}

pub(crate) fn set_options(
    db: &DatabaseConnection,
    options: &NetworkOptions,
) -> Result<(), StorageError> {
    network_option::Entity::insert(network_option::ActiveModel {
        id: Set(OPTIONS_ROW),
        mode: Set(encode(&options.mode)?),
        bypass: Set(encode(&options.bypass)?),
        revocation: Set(encode(&options.revocation)?),
    })
    .on_conflict(
        OnConflict::column(network_option::Column::Id)
            .update_columns([
                network_option::Column::Mode,
                network_option::Column::Bypass,
                network_option::Column::Revocation,
            ])
            .to_owned(),
    )
    .exec_without_returning(db)
    .map_err(backend)?;
    Ok(())
}

pub(crate) fn set_account_proxy(
    db: &DatabaseConnection,
    account: AccountId,
    route: Option<&ProxyRoute>,
) -> Result<(), StorageError> {
    let Some(route) = route else {
        account_proxy::Entity::delete_by_id(account.get())
            .exec(db)
            .map_err(backend)?;
        return Ok(());
    };
    account_proxy::Entity::insert(account_proxy::ActiveModel {
        account_id: Set(account.get()),
        route: Set(encode(route)?),
    })
    .on_conflict(
        OnConflict::column(account_proxy::Column::AccountId)
            .update_column(account_proxy::Column::Route)
            .to_owned(),
    )
    .exec_without_returning(db)
    .map_err(backend)?;
    Ok(())
}
