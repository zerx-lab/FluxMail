//! What the engine does from time to time with the old messages of a
//! mailbox; the policy goes with its mailbox.

use sea_orm::entity::prelude::*;

/// Move to the archive.
pub const ARCHIVE: &str = "archive";
/// Move to the trash.
pub const TRASH: &str = "trash";
/// Delete for good.
pub const DELETE: &str = "delete";

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "retention_policies")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub mailbox_id: i64,
    /// Messages dated at least this many days ago.
    pub older_than_days: i64,
    /// One of [`ARCHIVE`], [`TRASH`] and [`DELETE`].
    #[sea_orm(column_type = "Text")]
    pub action: String,
    /// Unread messages are left alone.
    #[sea_orm(column_type = "Integer", default_value = 0)]
    pub only_read: bool,
    /// Flagged messages are left alone.
    #[sea_orm(column_type = "Integer", default_value = 0)]
    pub skip_flagged: bool,
    /// The mailbox the person archives in; `NULL` for the server's own.
    pub archive_id: Option<i64>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {
    #[sea_orm(
        belongs_to = "super::mailbox::Entity",
        from = "Column::MailboxId",
        to = "super::mailbox::Column::Id",
        on_delete = "Cascade"
    )]
    Mailbox,
    #[sea_orm(
        belongs_to = "super::mailbox::Entity",
        from = "Column::ArchiveId",
        to = "super::mailbox::Column::Id",
        on_delete = "SetNull"
    )]
    Archive,
}

impl ActiveModelBehavior for ActiveModel {}
