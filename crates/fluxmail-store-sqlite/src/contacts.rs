//! The address book of the [`Storage`](fluxmail_engine::Storage) impl:
//! contacts, the address books of an account's CardDAV server, and the
//! server itself.

use std::io;

use fluxmail_engine::{
    BookState, ContactCandidate, ContactLink, ContactState, StorageError, StoredAddressBook,
    StoredContact, contact_search_text,
};
use fluxmail_proto::{
    AccountId, CardDavSettings, Contact, ContactAddress, ContactDate, ContactFields, ContactId,
    ContactPhoto, ContactSource, ContactSummary, ContactUrl, MessageId,
};
use sea_orm::sea_query::{Expr, OnConflict};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseConnection, DbErr, EntityTrait,
    FromQueryResult, QueryFilter, QueryOrder, QuerySelect, Set,
};
use serde::{Deserialize, Serialize};

use crate::convert::{decode, encode};
use crate::db::{backend, write};
use crate::entity::{address_book, card_dav_setting, contact};

pub(crate) fn remember_recipients(db: &DatabaseConnection) -> Result<bool, StorageError> {
    use crate::entity::contact_preference::Entity;
    Ok(Entity::find_by_id(1)
        .one(db)
        .map_err(backend)?
        .is_none_or(|row| row.remember_recipients))
}

pub(crate) fn set_remember_recipients(
    db: &DatabaseConnection,
    enabled: bool,
) -> Result<(), StorageError> {
    use crate::entity::contact_preference::{ActiveModel, Column, Entity};
    Entity::insert(ActiveModel {
        id: Set(1),
        remember_recipients: Set(enabled),
    })
    .on_conflict(
        OnConflict::column(Column::Id)
            .update_column(Column::RememberRecipients)
            .to_owned(),
    )
    .exec_without_returning(db)
    .map_err(backend)?;
    Ok(())
}

pub(crate) fn forgotten_addresses(db: &DatabaseConnection) -> Result<Vec<String>, StorageError> {
    use crate::entity::forgotten_address::{Column, Entity};
    Ok(Entity::find()
        .order_by_asc(Column::Address)
        .all(db)
        .map_err(backend)?
        .into_iter()
        .map(|row| row.address)
        .collect())
}

pub(crate) fn forget_addresses(
    db: &DatabaseConnection,
    addresses: &[String],
) -> Result<(), StorageError> {
    use crate::entity::forgotten_address::{ActiveModel, Column, Entity};
    if addresses.is_empty() {
        return Ok(());
    }
    Entity::insert_many(addresses.iter().map(|address| ActiveModel {
        address: Set(address.clone()),
    }))
    .on_conflict(OnConflict::column(Column::Address).do_nothing().to_owned())
    .exec_without_returning(db)
    .map_err(backend)?;
    Ok(())
}

pub(crate) fn unforget_addresses(
    db: &DatabaseConnection,
    addresses: &[String],
) -> Result<(), StorageError> {
    use crate::entity::forgotten_address::{Column, Entity};
    if addresses.is_empty() {
        return Ok(());
    }
    Entity::delete_many()
        .filter(Column::Address.is_in(addresses.iter().cloned()))
        .exec(db)
        .map_err(backend)?;
    Ok(())
}

pub(crate) fn contact_scan_cursor(
    db: &DatabaseConnection,
    account: AccountId,
) -> Result<MessageId, StorageError> {
    use crate::entity::contact_scan::Entity;
    let row = Entity::find_by_id(account.get()).one(db).map_err(backend)?;
    Ok(MessageId::new(row.map_or(0, |row| row.last_message_id)))
}

pub(crate) fn set_contact_scan_cursor(
    db: &DatabaseConnection,
    account: AccountId,
    cursor: MessageId,
) -> Result<(), StorageError> {
    use crate::entity::contact_scan::{ActiveModel, Column, Entity};
    Entity::insert(ActiveModel {
        account_id: Set(account.get()),
        last_message_id: Set(cursor.get()),
    })
    .on_conflict(
        OnConflict::column(Column::AccountId)
            .update_column(Column::LastMessageId)
            .to_owned(),
    )
    .exec_without_returning(db)
    .map_err(backend)?;
    Ok(())
}

fn state_text(state: ContactState) -> &'static str {
    match state {
        ContactState::Clean => "clean",
        ContactState::Created => "created",
        ContactState::Modified => "modified",
        ContactState::Deleted => "deleted",
    }
}

fn state_of(text: &str) -> Result<ContactState, StorageError> {
    Ok(match text {
        "clean" => ContactState::Clean,
        "created" => ContactState::Created,
        "modified" => ContactState::Modified,
        "deleted" => ContactState::Deleted,
        other => {
            return Err(StorageError::backend(io::Error::other(format!(
                "unrecognized contact state {other:?}"
            ))));
        }
    })
}

/// What `contacts.details` holds, as it is written: the fields of a
/// contact that have no column of their own.
#[derive(Serialize)]
struct DetailsRef<'a> {
    given_name: &'a str,
    family_name: &'a str,
    nickname: &'a str,
    addresses: &'a [ContactAddress],
    birthday: Option<ContactDate>,
    anniversary: Option<ContactDate>,
    urls: &'a [ContactUrl],
    photo: Option<&'a ContactPhoto>,
    categories: &'a [String],
}

/// What `contacts.details` holds, as it is read. A key a row lacks is the
/// field being empty.
#[derive(Default, Deserialize)]
#[serde(default)]
struct Details {
    given_name: String,
    family_name: String,
    nickname: String,
    addresses: Vec<ContactAddress>,
    birthday: Option<ContactDate>,
    anniversary: Option<ContactDate>,
    urls: Vec<ContactUrl>,
    photo: Option<ContactPhoto>,
    categories: Vec<String>,
}

/// A contact as stored, with the address book's name as the book is known
/// now.
fn convert(
    row: contact::Model,
    books: &[address_book::Model],
) -> Result<StoredContact, StorageError> {
    let link = match (&row.book_href, &row.href) {
        (Some(book), Some(href)) => Some(ContactLink {
            book: book.clone(),
            href: href.clone(),
            etag: row.etag.clone(),
        }),
        _ => None,
    };
    let source = row
        .account_id
        .map(|account| resolve_source(account, row.addressbook, row.book_href.as_deref(), books));
    let details: Details = decode(&row.details)?;
    Ok(StoredContact {
        contact: Contact {
            id: ContactId::new(row.id),
            fields: ContactFields {
                name: row.name,
                emails: decode(&row.emails)?,
                phones: decode(&row.phones)?,
                organization: row.organization,
                department: row.department,
                notes: row.notes,
                given_name: details.given_name,
                family_name: details.family_name,
                nickname: details.nickname,
                title: row.title,
                addresses: details.addresses,
                birthday: details.birthday,
                anniversary: details.anniversary,
                urls: details.urls,
                photo: details.photo,
                categories: details.categories,
            },
            uid: row.uid,
            collected: row.collected,
            uses: row.uses,
            last_used: row.last_used,
            source,
        },
        link,
        vcard: row.vcard,
        members: row.members.as_deref().map(decode).transpose()?,
        state: state_of(&row.state)?,
    })
}

fn resolve_source(
    account: i64,
    fallback: String,
    href: Option<&str>,
    books: &[address_book::Model],
) -> ContactSource {
    let known = href.and_then(|href| {
        books
            .iter()
            .find(|book| book.account_id == account && book.href == href)
    });
    ContactSource {
        account: AccountId::new(account),
        addressbook: known.map_or(fallback, |book| book.name.clone()),
    }
}

fn all_books(db: &impl ConnectionTrait) -> Result<Vec<address_book::Model>, StorageError> {
    address_book::Entity::find().all(db).map_err(backend)
}

fn converted(
    db: &impl ConnectionTrait,
    rows: Vec<contact::Model>,
) -> Result<Vec<StoredContact>, StorageError> {
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let books = all_books(db)?;
    rows.into_iter().map(|row| convert(row, &books)).collect()
}

fn active(stored: &StoredContact) -> Result<contact::ActiveModel, StorageError> {
    let fields = &stored.contact.fields;
    let source = stored.contact.source.as_ref();
    let details = DetailsRef {
        given_name: &fields.given_name,
        family_name: &fields.family_name,
        nickname: &fields.nickname,
        addresses: &fields.addresses,
        birthday: fields.birthday,
        anniversary: fields.anniversary,
        urls: &fields.urls,
        photo: fields.photo.as_ref(),
        categories: &fields.categories,
    };
    Ok(contact::ActiveModel {
        uid: Set(stored.contact.uid.clone()),
        name: Set(fields.name.clone()),
        emails: Set(encode(&fields.emails)?),
        phones: Set(encode(&fields.phones)?),
        organization: Set(fields.organization.clone()),
        department: Set(fields.department.clone()),
        title: Set(fields.title.clone()),
        notes: Set(fields.notes.clone()),
        search: Set(contact_search_text(fields)),
        collected: Set(stored.contact.collected),
        uses: Set(stored.contact.uses),
        last_used: Set(stored.contact.last_used),
        account_id: Set(source.map(|source| source.account.get())),
        addressbook: Set(source
            .map(|source| source.addressbook.clone())
            .unwrap_or_default()),
        book_href: Set(stored.link.as_ref().map(|link| link.book.clone())),
        href: Set(stored.link.as_ref().map(|link| link.href.clone())),
        etag: Set(stored.link.as_ref().and_then(|link| link.etag.clone())),
        vcard: Set(stored.vcard.clone()),
        state: Set(state_text(stored.state).to_owned()),
        details: Set(encode(&details)?),
        members: Set(stored.members.as_ref().map(encode).transpose()?),
        ..Default::default()
    })
}

pub(crate) fn contacts(
    db: &impl ConnectionTrait,
    terms: &[String],
) -> Result<Vec<StoredContact>, StorageError> {
    let mut query = contact::Entity::find()
        .filter(contact::Column::State.ne("deleted"))
        .filter(contact::Column::Members.is_null());
    for term in terms {
        // `instr` reads the term literally: `LIKE` would take a `%` or `_`
        // the person typed as a wildcard.
        query = query.filter(Expr::cust_with_values(
            "instr(\"search\", ?) > 0",
            [term.as_str()],
        ));
    }
    let rows = query
        .order_by_asc(contact::Column::Id)
        .all(db)
        .map_err(backend)?;
    converted(db, rows)
}

#[derive(Debug, FromQueryResult)]
struct CandidateRow {
    id: i64,
    uid: String,
    name: String,
    organization: String,
    department: Option<String>,
    title: String,
    emails: String,
    collected: bool,
    uses: u32,
    last_used: Option<i64>,
    account_id: Option<i64>,
    addressbook: String,
    book_href: Option<String>,
    search: String,
}

pub(crate) fn contact_candidates(
    db: &impl ConnectionTrait,
    searchable: bool,
) -> Result<Vec<ContactCandidate>, StorageError> {
    use contact::Column;
    let query = contact::Entity::find()
        .select_only()
        .columns([
            Column::Id,
            Column::Uid,
            Column::Name,
            Column::Organization,
            Column::Department,
            Column::Title,
            Column::Emails,
            Column::Collected,
            Column::Uses,
            Column::LastUsed,
            Column::AccountId,
            Column::Addressbook,
            Column::BookHref,
        ])
        .filter(Column::State.ne("deleted"))
        .filter(Column::Members.is_null());
    let query = if searchable {
        query.column(Column::Search)
    } else {
        query.column_as(Expr::val(""), "search")
    };
    let rows = query
        .into_model::<CandidateRow>()
        .all(db)
        .map_err(backend)?;
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let books = if rows.iter().any(|row| row.book_href.is_some()) {
        all_books(db)?
    } else {
        Vec::new()
    };
    rows.into_iter()
        .map(|row| {
            let source = row.account_id.map(|account| {
                resolve_source(account, row.addressbook, row.book_href.as_deref(), &books)
            });
            Ok(ContactCandidate {
                summary: ContactSummary {
                    id: ContactId::new(row.id),
                    uid: row.uid,
                    name: row.name,
                    organization: row.organization,
                    department: row.department.unwrap_or_default(),
                    title: row.title,
                    book: ContactCandidate::book_key(source.as_ref(), row.book_href.as_deref()),
                    emails: decode(&row.emails)?,
                    collected: row.collected,
                    uses: row.uses,
                    last_used: row.last_used,
                    source,
                },
                search: row.search,
            })
        })
        .collect()
}

pub(crate) fn contacts_by_email(
    db: &impl ConnectionTrait,
    address: &str,
) -> Result<Vec<StoredContact>, StorageError> {
    let rows = contact::Entity::find()
        .filter(contact::Column::State.ne("deleted"))
        .filter(contact::Column::Members.is_null())
        .filter(Expr::cust_with_values(
            "EXISTS (SELECT 1 FROM json_each(contacts.emails) AS email \
             WHERE lower(json_extract(email.value, '$.address')) = lower(?))",
            [address],
        ))
        .all(db)
        .map_err(backend)?;
    converted(db, rows)
}

pub(crate) fn contact_groups(
    db: &impl ConnectionTrait,
) -> Result<Vec<StoredContact>, StorageError> {
    let rows = contact::Entity::find()
        .filter(contact::Column::State.ne("deleted"))
        .filter(contact::Column::Members.is_not_null())
        .order_by_asc(contact::Column::Id)
        .all(db)
        .map_err(backend)?;
    converted(db, rows)
}

pub(crate) fn contact(
    db: &impl ConnectionTrait,
    id: ContactId,
) -> Result<Option<StoredContact>, StorageError> {
    let rows = contact::Entity::find_by_id(id.get())
        .all(db)
        .map_err(backend)?;
    Ok(converted(db, rows)?.into_iter().next())
}

pub(crate) fn insert_contact(
    db: &impl ConnectionTrait,
    stored: &StoredContact,
) -> Result<ContactId, StorageError> {
    let row = active(stored)?.insert(db).map_err(backend)?;
    Ok(ContactId::new(row.id))
}

pub(crate) fn update_contact(
    db: &impl ConnectionTrait,
    stored: &StoredContact,
) -> Result<bool, StorageError> {
    let mut row = active(stored)?;
    row.id = sea_orm::ActiveValue::Unchanged(stored.contact.id.get());
    match row.update(db) {
        Ok(_) => Ok(true),
        Err(DbErr::RecordNotUpdated) => Ok(false),
        Err(error) => Err(backend(error)),
    }
}

pub(crate) fn import_contact_roster(
    db: &DatabaseConnection,
    writes: Vec<fluxmail_engine::ContactRosterWrite>,
) -> Result<(), StorageError> {
    write(db, |txn| {
        for change in writes {
            if let Some(id) = change.target() {
                let held = contact(txn, id)?;
                if !update_contact(txn, &change.materialize(held)?)? {
                    return Err(StorageError::Duplicate);
                }
            } else {
                insert_contact(txn, &change.materialize(None)?)?;
            }
        }
        Ok(())
    })
}

pub(crate) fn replace_contact_with_recovery(
    db: &DatabaseConnection,
    remote: &StoredContact,
    recovery: &StoredContact,
) -> Result<(), StorageError> {
    write(db, |transaction| {
        if !update_contact(transaction, remote)? {
            return Err(StorageError::backend(io::Error::other(
                "the contact whose edits conflicted no longer exists",
            )));
        }
        insert_contact(transaction, recovery)?;
        Ok(())
    })
}

pub(crate) fn delete_contact(
    db: &impl ConnectionTrait,
    id: ContactId,
) -> Result<bool, StorageError> {
    let deleted = contact::Entity::delete_by_id(id.get())
        .exec(db)
        .map_err(backend)?;
    Ok(deleted.rows_affected > 0)
}

pub(crate) fn book_contacts(
    db: &impl ConnectionTrait,
    account: AccountId,
    book: &str,
) -> Result<Vec<StoredContact>, StorageError> {
    let rows = contact::Entity::find()
        .filter(contact::Column::AccountId.eq(account.get()))
        .filter(contact::Column::BookHref.eq(book))
        .order_by_asc(contact::Column::Id)
        .all(db)
        .map_err(backend)?;
    converted(db, rows)
}

pub(crate) fn address_books(
    db: &impl ConnectionTrait,
    account: AccountId,
) -> Result<Vec<StoredAddressBook>, StorageError> {
    Ok(address_book::Entity::find()
        .filter(address_book::Column::AccountId.eq(account.get()))
        .order_by_asc(address_book::Column::Id)
        .all(db)
        .map_err(backend)?
        .into_iter()
        .map(|row| StoredAddressBook {
            account,
            href: row.href,
            name: row.name,
            state: BookState {
                ctag: row.ctag,
                sync_token: row.sync_token,
            },
        })
        .collect())
}

pub(crate) fn put_address_book(
    db: &impl ConnectionTrait,
    book: &StoredAddressBook,
) -> Result<(), StorageError> {
    address_book::Entity::insert(address_book::ActiveModel {
        account_id: Set(book.account.get()),
        href: Set(book.href.clone()),
        name: Set(book.name.clone()),
        ctag: Set(book.state.ctag.clone()),
        sync_token: Set(book.state.sync_token.clone()),
        ..Default::default()
    })
    .on_conflict(
        OnConflict::columns([address_book::Column::AccountId, address_book::Column::Href])
            .update_columns([
                address_book::Column::Name,
                address_book::Column::Ctag,
                address_book::Column::SyncToken,
            ])
            .to_owned(),
    )
    .exec_without_returning(db)
    .map_err(backend)?;
    Ok(())
}

pub(crate) fn delete_address_book(
    db: &DatabaseConnection,
    account: AccountId,
    href: &str,
) -> Result<(), StorageError> {
    write(db, |transaction| {
        contact::Entity::delete_many()
            .filter(contact::Column::AccountId.eq(account.get()))
            .filter(contact::Column::BookHref.eq(href))
            .exec(transaction)
            .map_err(backend)?;
        address_book::Entity::delete_many()
            .filter(address_book::Column::AccountId.eq(account.get()))
            .filter(address_book::Column::Href.eq(href))
            .exec(transaction)
            .map_err(backend)?;
        Ok(())
    })
}

pub(crate) fn card_dav(
    db: &impl ConnectionTrait,
    account: AccountId,
) -> Result<Option<CardDavSettings>, StorageError> {
    Ok(card_dav_setting::Entity::find_by_id(account.get())
        .one(db)
        .map_err(backend)?
        .map(|row| CardDavSettings {
            url: row.url,
            username: row.username,
        }))
}

pub(crate) fn set_card_dav(
    db: &DatabaseConnection,
    account: AccountId,
    settings: Option<&CardDavSettings>,
) -> Result<(), StorageError> {
    write(db, |transaction| {
        match settings {
            Some(settings) => {
                card_dav_setting::Entity::insert(card_dav_setting::ActiveModel {
                    account_id: Set(account.get()),
                    url: Set(settings.url.clone()),
                    username: Set(settings.username.clone()),
                })
                .on_conflict(
                    OnConflict::column(card_dav_setting::Column::AccountId)
                        .update_columns([
                            card_dav_setting::Column::Url,
                            card_dav_setting::Column::Username,
                        ])
                        .to_owned(),
                )
                .exec_without_returning(transaction)
                .map_err(backend)?;
            }
            None => {
                contact::Entity::delete_many()
                    .filter(contact::Column::AccountId.eq(account.get()))
                    .exec(transaction)
                    .map_err(backend)?;
                address_book::Entity::delete_many()
                    .filter(address_book::Column::AccountId.eq(account.get()))
                    .exec(transaction)
                    .map_err(backend)?;
                card_dav_setting::Entity::delete_by_id(account.get())
                    .exec(transaction)
                    .map_err(backend)?;
            }
        }
        Ok(())
    })
}
