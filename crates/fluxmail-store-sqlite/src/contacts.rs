//! The address book of the [`Storage`](fluxmail_engine::Storage) impl:
//! contacts, the address books of an account's CardDAV server, and the
//! server itself.

use std::io;

use fluxmail_engine::{
    BookState, ContactLink, ContactState, StorageError, StoredAddressBook, StoredContact,
    contact_search_text,
};
use fluxmail_proto::{
    AccountId, CardDavSettings, Contact, ContactFields, ContactId, ContactSource,
};
use sea_orm::sea_query::{Expr, OnConflict};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseConnection, DbErr, EntityTrait,
    QueryFilter, QueryOrder, Set,
};

use crate::convert::{decode, encode};
use crate::db::{backend, write};
use crate::entity::{address_book, card_dav_setting, contact};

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
    let source = row.account_id.map(|account| {
        let known = row.book_href.as_ref().and_then(|href| {
            books
                .iter()
                .find(|book| book.account_id == account && &book.href == href)
        });
        ContactSource {
            account: AccountId::new(account),
            addressbook: known.map_or_else(|| row.addressbook.clone(), |book| book.name.clone()),
        }
    });
    Ok(StoredContact {
        contact: Contact {
            id: ContactId::new(row.id),
            fields: ContactFields {
                name: row.name,
                emails: decode(&row.emails)?,
                phones: decode(&row.phones)?,
                organization: row.organization,
                notes: row.notes,
            },
            uid: row.uid,
            collected: row.collected,
            uses: row.uses,
            last_used: row.last_used,
            source,
        },
        link,
        vcard: row.vcard,
        state: state_of(&row.state)?,
    })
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
    Ok(contact::ActiveModel {
        uid: Set(stored.contact.uid.clone()),
        name: Set(fields.name.clone()),
        emails: Set(encode(&fields.emails)?),
        phones: Set(encode(&fields.phones)?),
        organization: Set(fields.organization.clone()),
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
        ..Default::default()
    })
}

pub(crate) fn contacts(
    db: &impl ConnectionTrait,
    terms: &[String],
) -> Result<Vec<StoredContact>, StorageError> {
    let mut query = contact::Entity::find().filter(contact::Column::State.ne("deleted"));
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
