use sea_orm::entity::prelude::*;

/// How far a mailbox was looked through for files.
#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "attachment_coverage")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub mailbox_id: i64,
    /// What `position` holds for.
    #[sea_orm(column_type = "Text")]
    pub epoch: String,
    #[sea_orm(column_type = "Text", nullable)]
    pub position: Option<String>,
    pub examined: i64,
    pub missed: i64,
    pub total: Option<i64>,
    pub oldest: Option<i64>,
    #[sea_orm(column_type = "Integer")]
    pub complete: bool,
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
