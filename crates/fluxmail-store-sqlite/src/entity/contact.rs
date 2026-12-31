//! A contact of the address book: one the person keeps, one the engine
//! collected from the mail they sent, or one synced with a CardDAV server.

use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "contacts")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i64,
    /// The vCard `UID`.
    #[sea_orm(column_type = "Text")]
    pub uid: String,
    #[sea_orm(column_type = "Text")]
    pub name: String,
    /// JSON array of `ContactEmail`.
    #[sea_orm(column_type = "Text")]
    pub emails: String,
    /// JSON array of `ContactPhone`.
    #[sea_orm(column_type = "Text")]
    pub phones: String,
    #[sea_orm(column_type = "Text")]
    pub organization: String,
    #[sea_orm(column_type = "Text")]
    pub notes: String,
    /// Lowercase search terms, including the organization, department and title.
    #[sea_orm(column_type = "Text")]
    pub search: String,
    #[sea_orm(column_type = "Integer")]
    pub collected: bool,
    pub uses: u32,
    /// Seconds since the Unix epoch, UTC.
    pub last_used: Option<i64>,
    /// The account whose CardDAV server holds the contact; `NULL` for a
    /// contact of this device.
    pub account_id: Option<i64>,
    /// The address book's name when it is not known (the contact waits to
    /// be written to the server), else the name in `address_books`.
    #[sea_orm(column_type = "Text")]
    pub addressbook: String,
    /// The address book's URL; `NULL` until the contact is on the server.
    #[sea_orm(column_type = "Text")]
    pub book_href: Option<String>,
    #[sea_orm(column_type = "Text")]
    pub href: Option<String>,
    #[sea_orm(column_type = "Text")]
    pub etag: Option<String>,
    /// The card as last written or read.
    #[sea_orm(column_type = "Text")]
    pub vcard: Option<String>,
    /// `clean`, `created`, `modified` or `deleted`.
    #[sea_orm(column_type = "Text")]
    pub state: String,
    /// JSON object of what a contact has besides the columns above: its
    /// given and family name, nickname, postal addresses, birthday,
    /// anniversary, web addresses, photo and categories (`ContactDetails`).
    #[sea_orm(column_type = "Text", default_value = "{}")]
    pub details: String,
    /// JSON array of the `UID`s a contact group lists; `NULL` for a
    /// contact.
    #[sea_orm(column_type = "Text")]
    pub members: Option<String>,
    /// Kept outside the photo-bearing details for directory listings.
    #[sea_orm(column_type = "Text")]
    pub department: Option<String>,
    #[sea_orm(column_type = "Text", default_value = "")]
    pub title: String,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {
    #[sea_orm(
        belongs_to = "super::account::Entity",
        from = "Column::AccountId",
        to = "super::account::Column::Id",
        on_delete = "Cascade"
    )]
    Account,
}

impl ActiveModelBehavior for ActiveModel {}
