//! Whether the person wants the new mail of a folder announced, against the
//! default of its role. A folder without a row follows the default; a row
//! goes with its folder.

use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "mailbox_notifications")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub mailbox_id: i64,
    #[sea_orm(column_type = "Integer")]
    pub notify: bool,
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
}

impl ActiveModelBehavior for ActiveModel {}
