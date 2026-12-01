//! SQLite storage for the FluxMail engine: the local client's database.
//!
//! One file per engine, read and written through SeaORM (the synchronous
//! `sea-orm-sync` over `rusqlite`). The schema is versioned with
//! `PRAGMA user_version` and migrated forward on open by the append-only
//! steps of [`migrate`]; a database written by a newer build is refused
//! rather than guessed at. Development builds also sync the [`entity`]
//! definitions into the database, see [`SchemaMode`].

mod accounts;
mod convert;
mod db;
pub mod entity;
mod mailboxes;
mod messages;
mod migrate;
mod worker;

use std::fs;
use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};

use fluxmail_engine::{
    DirtyMessage, MailboxRecord, MailboxStatus, MailboxesReplaced, MessageLocation, MessageRef,
    NewMessage, Storage, StorageError, StoredMailbox, Uid,
};
use fluxmail_proto::{
    Account, AccountId, Failure, FailureKind, MailboxId, MessageFlags, MessageId, MessageScope,
    MessageSummary, NewAccount, ServerSettings,
};
use rusqlite::Connection;

pub use migrate::SchemaMode;

use worker::Worker;

/// The module path of every entity, for the schema sync's registry lookup.
const ENTITY_PREFIX: &str = concat!(module_path!(), "::entity::*");

/// A [`Storage`] in one SQLite database.
#[derive(Debug)]
pub struct SqliteStorage {
    worker: Worker,
}

/// Why a database could not be opened.
#[derive(Debug, thiserror::Error)]
pub enum OpenError {
    #[error("cannot create the database directory {}: {source}", path.display())]
    CreateDir {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("cannot open the database: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("the database has schema version {found}, newer than this build's {supported}")]
    TooNew { found: i64, supported: i64 },
    #[error("the database is damaged and was not migrated: {problems}")]
    Corrupt { problems: String },
    #[error("cannot back the database up to {} before migrating it: {source}", path.display())]
    Backup {
        path: PathBuf,
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },
    #[error("cannot migrate the database to schema version {version}; it is unchanged: {source}")]
    Migration {
        version: i64,
        #[source]
        source: rusqlite::Error,
    },
    #[error("cannot sync the database schema with the entities: {0}")]
    Schema(#[from] sea_orm::DbErr),
    #[error("cannot start the database thread: {0}")]
    Thread(#[source] std::io::Error),
}

impl From<OpenError> for Failure {
    fn from(error: OpenError) -> Self {
        Failure::new(FailureKind::Unavailable, error.to_string())
    }
}

impl SqliteStorage {
    /// Opens or creates the database at `path`, creating its directory.
    pub fn open(path: &Path) -> Result<Self, OpenError> {
        Self::open_with(path, SchemaMode::default())
    }

    /// [`open`](Self::open) with an explicit [`SchemaMode`].
    pub fn open_with(path: &Path, mode: SchemaMode) -> Result<Self, OpenError> {
        if let Some(dir) = path.parent().filter(|dir| !dir.as_os_str().is_empty()) {
            fs::create_dir_all(dir).map_err(|source| OpenError::CreateDir {
                path: dir.to_owned(),
                source,
            })?;
        }
        Self::init(
            Connection::open(path)?,
            migrate::MIGRATIONS,
            Some(path),
            mode,
        )
    }

    /// A private database that lives as long as the storage.
    pub fn open_in_memory() -> Result<Self, OpenError> {
        Self::open_in_memory_with(SchemaMode::default())
    }

    /// [`open_in_memory`](Self::open_in_memory) with an explicit
    /// [`SchemaMode`].
    pub fn open_in_memory_with(mode: SchemaMode) -> Result<Self, OpenError> {
        Self::init(
            Connection::open_in_memory()?,
            migrate::MIGRATIONS,
            None,
            mode,
        )
    }

    pub(crate) fn init(
        mut connection: Connection,
        steps: &[&str],
        backup_base: Option<&Path>,
        mode: SchemaMode,
    ) -> Result<Self, OpenError> {
        migrate::prepare(&mut connection, steps, backup_base)?;
        Ok(Self {
            worker: Worker::start(connection, mode)?,
        })
    }
}

impl Storage for SqliteStorage {
    fn accounts(&self) -> Result<Vec<Account>, StorageError> {
        self.worker.run(accounts::list)
    }

    fn account(&self, id: AccountId) -> Result<Option<Account>, StorageError> {
        self.worker.run(move |db| accounts::get(db, id))
    }

    fn insert_account(&mut self, account: &NewAccount) -> Result<Account, StorageError> {
        let account = account.clone();
        self.worker.run(move |db| accounts::insert(db, &account))
    }

    fn set_account_settings(
        &mut self,
        id: AccountId,
        settings: &ServerSettings,
    ) -> Result<Option<Account>, StorageError> {
        let settings = settings.clone();
        self.worker
            .run(move |db| accounts::set_settings(db, id, &settings))
    }

    fn delete_account(&mut self, id: AccountId) -> Result<bool, StorageError> {
        self.worker.run(move |db| accounts::delete(db, id))
    }

    fn mailboxes(&self, account: Option<AccountId>) -> Result<Vec<StoredMailbox>, StorageError> {
        self.worker.run(move |db| mailboxes::list(db, account))
    }

    fn mailbox(&self, id: MailboxId) -> Result<Option<StoredMailbox>, StorageError> {
        self.worker.run(move |db| mailboxes::get(db, id))
    }

    fn replace_mailboxes(
        &mut self,
        account: AccountId,
        listing: &[MailboxRecord],
    ) -> Result<MailboxesReplaced, StorageError> {
        let listing = listing.to_vec();
        self.worker
            .run(move |db| mailboxes::replace(db, account, &listing))
    }

    fn set_mailbox_counts(
        &mut self,
        id: MailboxId,
        total: u32,
        unread: u32,
    ) -> Result<bool, StorageError> {
        self.worker
            .run(move |db| mailboxes::set_counts(db, id, total, unread))
    }

    fn set_mailbox_status(
        &mut self,
        id: MailboxId,
        status: &MailboxStatus,
    ) -> Result<bool, StorageError> {
        let status = *status;
        self.worker
            .run(move |db| mailboxes::set_status(db, id, &status))
    }

    fn reset_mailbox(
        &mut self,
        id: MailboxId,
        uid_validity: u32,
    ) -> Result<Vec<MessageId>, StorageError> {
        self.worker
            .run(move |db| mailboxes::reset(db, id, uid_validity))
    }

    fn messages(
        &self,
        scope: MessageScope,
        before: Option<MessageId>,
        limit: u32,
    ) -> Result<Vec<MessageSummary>, StorageError> {
        self.worker
            .run(move |db| messages::page(db, scope, before, limit))
    }

    fn newest_refs(&self, mailbox: MailboxId, limit: u32) -> Result<Vec<MessageRef>, StorageError> {
        self.worker
            .run(move |db| messages::newest_refs(db, mailbox, limit))
    }

    fn refs_in(
        &self,
        mailbox: MailboxId,
        uids: RangeInclusive<Uid>,
    ) -> Result<Vec<MessageRef>, StorageError> {
        self.worker
            .run(move |db| messages::refs_in(db, mailbox, &uids))
    }

    fn insert_messages(
        &mut self,
        mailbox: MailboxId,
        messages: Vec<NewMessage>,
    ) -> Result<Vec<MessageSummary>, StorageError> {
        self.worker
            .run(move |db| messages::insert(db, mailbox, messages))
    }

    fn set_flags(
        &mut self,
        changes: &[(MessageId, MessageFlags)],
        dirty: bool,
    ) -> Result<Vec<MessageSummary>, StorageError> {
        let changes = changes.to_vec();
        self.worker
            .run(move |db| messages::set_flags(db, &changes, dirty))
    }

    fn clear_dirty(&mut self, sent: &[(MessageId, MessageFlags)]) -> Result<(), StorageError> {
        let sent = sent.to_vec();
        self.worker.run(move |db| messages::clear_dirty(db, &sent))
    }

    fn delete_messages(&mut self, ids: &[MessageId]) -> Result<(), StorageError> {
        let ids = ids.to_vec();
        self.worker.run(move |db| messages::delete(db, &ids))
    }

    fn dirty_messages(&self, account: AccountId) -> Result<Vec<DirtyMessage>, StorageError> {
        self.worker.run(move |db| messages::dirty(db, account))
    }

    fn message_location(&self, id: MessageId) -> Result<Option<MessageLocation>, StorageError> {
        self.worker.run(move |db| messages::location(db, id))
    }

    fn message_body(&self, id: MessageId) -> Result<Option<Vec<u8>>, StorageError> {
        self.worker.run(move |db| messages::body(db, id))
    }

    fn set_message_body(
        &mut self,
        id: MessageId,
        raw: Vec<u8>,
        preview: String,
    ) -> Result<Option<MessageSummary>, StorageError> {
        self.worker
            .run(move |db| messages::set_body(db, id, raw, preview))
    }
}
