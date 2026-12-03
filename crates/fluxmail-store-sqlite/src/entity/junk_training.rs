//! How the junk filter learned a message: as which kind and from which
//! tokens, so that learning it again takes back exactly those counts. The
//! record goes with the message; what it added to `junk_tokens` stays.

use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
#[sea_orm(table_name = "junk_trainings")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub message_id: i64,
    /// Learned as junk (`true`) or as not junk.
    #[sea_orm(column_type = "Integer")]
    pub junk: bool,
    /// JSON array of the tokens, each once.
    #[sea_orm(column_type = "Text")]
    pub tokens: String,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {
    #[sea_orm(
        belongs_to = "super::message::Entity",
        from = "Column::MessageId",
        to = "super::message::Column::Id",
        on_delete = "Cascade"
    )]
    Message,
}

impl ActiveModelBehavior for ActiveModel {}
