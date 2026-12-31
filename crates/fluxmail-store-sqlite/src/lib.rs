//! SQLite storage for the FluxMail engine: the local client's database.
//!
//! One file per engine, read and written through SeaORM (the synchronous
//! `sea-orm-sync` over `rusqlite`). The schema is versioned with
//! `PRAGMA user_version` and migrated forward on open by the append-only
//! steps of [`migrate`]; a database written by a newer build is refused
//! rather than guessed at. Development builds also sync the [`entity`]
//! definitions into the database, see [`SchemaMode`].

mod accounts;
mod attachment_archive;
mod attachment_index;
mod attachment_results;
mod attachment_usage;
mod bodies;
mod calendar;
mod categories;
mod contacts;
mod convert;
mod db;
mod dkim;
pub mod entity;
mod identities;
mod invitations;
mod junk;
mod kept_records;
mod key_publications;
mod keys;
mod local_rules;
mod mailboxes;
mod marks;
mod merge;
mod messages;
mod migrate;
mod network;
mod notifications;
mod organizer;
mod outbox;
mod parked;
mod pop;
mod queue;
mod receipts;
mod relocate;
mod reminders;
mod remote_content;
mod removal;
mod retention;
mod saved_searches;
mod search;
mod sender_logos;
mod site_icons;
mod smime;
mod tags;
mod templates;
mod threads;
mod uids;
mod views;
mod worker;

use std::collections::{HashMap, HashSet};
use std::fs;
use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};

use fluxmail_engine::{
    ArchiveCoverage, ArchivedFiles, AttachmentListing, Authority, AutocryptPeer, BodyState,
    ContactCandidate, CopyState, DirectoryFields, DirtyMessage, DkimSetup, HeldKey, Inserted,
    InvitationRecord, JunkModel, JunkTraining, LocalRules, MailboxAccess, MailboxRecord,
    MailboxStatus, MailboxSwitched, MailboxUpdate, MailboxesReplaced, MaildropRename,
    MessageLocation, MessageRef, MessageText, NetworkOptions, NewCopy, NewKey, NewMessage,
    NewOutbox, ObjectRef, OpId, OpKind, OutboxEntry, OutboxPhase, QueueImport, QueuedOp, Relocated,
    Relocation, SenderLogoRecord, SiteIconRecord, Storage, StorageError, StoredAddressBook,
    StoredContact, StoredMailbox, StoredNetwork, StoredSmimeTrust, ThreadLinks, Uid,
};
use fluxmail_proto::{
    Account, AccountId, AttachmentFilter, AttachmentRef, AttachmentResults, Calendar,
    CalendarEvent, CalendarEventId, CalendarId, CalendarKind, CardDavSettings, CertificatePin,
    ContactId, CryptoScheme, Directory, DirectoryId, Failure, FailureKind, Identity,
    IdentityFields, IdentityId, KeyId, KeyInfo, KeyPublication, Keyserver, KeywordHue, MailboxId,
    MailboxRole, MessageFlags, MessageId, MessageScope, MessageSummary, NewAccount, OutboxId,
    OutboxState, PartId, Proxy, ProxyRoute, ReceiptPolicy, RemoteContentRule, SavedSearch,
    SavedSearchId, ScreenedSender, Screening, Search, SearchCriteria, SearchScope, SenderDecision,
    SenderGroup, SenderGroupCursor, SenderGrouping, SenderPolicies, ServerSettings, Tag, TagId,
    ThreadId, ThreadSummary, TrustedCertificate,
};
use fluxmail_proto::{CorrespondenceCursor, MessageRecord, ScopeCounts, ScopePick};
use rusqlite::Connection;

pub use migrate::SchemaMode;

use worker::Worker;

/// The module path of every entity, for the schema sync's registry lookup.
const ENTITY_PREFIX: &str = concat!(module_path!(), "::entity::*");

/// A [`Storage`] in one SQLite database.
#[derive(Debug)]
pub struct SqliteStorage {
    worker: Worker,
    /// See [`Storage::take_restored_alarm`].
    restored_alarm: bool,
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
            restored_alarm: false,
        })
    }
}

impl Storage for SqliteStorage {
    fn remember_recipients(&self) -> Result<bool, StorageError> {
        self.worker.run(contacts::remember_recipients)
    }

    fn set_remember_recipients(&mut self, enabled: bool) -> Result<(), StorageError> {
        self.worker
            .run(move |db| contacts::set_remember_recipients(db, enabled))
    }

    fn forgotten_addresses(&self) -> Result<Vec<String>, StorageError> {
        self.worker.run(contacts::forgotten_addresses)
    }

    fn forget_addresses(&mut self, addresses: &[String]) -> Result<(), StorageError> {
        let addresses = addresses.to_vec();
        self.worker
            .run(move |db| contacts::forget_addresses(db, &addresses))
    }

    fn unforget_addresses(&mut self, addresses: &[String]) -> Result<(), StorageError> {
        let addresses = addresses.to_vec();
        self.worker
            .run(move |db| contacts::unforget_addresses(db, &addresses))
    }

    fn contact_scan_cursor(&self, account: AccountId) -> Result<MessageId, StorageError> {
        self.worker
            .run(move |db| contacts::contact_scan_cursor(db, account))
    }

    fn set_contact_scan_cursor(
        &mut self,
        account: AccountId,
        cursor: MessageId,
    ) -> Result<(), StorageError> {
        self.worker
            .run(move |db| contacts::set_contact_scan_cursor(db, account, cursor))
    }

    // Accounts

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

    fn insert_account_with_identity(
        &mut self,
        account: &NewAccount,
    ) -> Result<(Account, Identity), StorageError> {
        let account = account.clone();
        self.worker
            .run(move |db| accounts::insert_with_identity(db, &account))
    }

    fn set_account_settings(
        &mut self,
        id: AccountId,
        settings: &ServerSettings,
    ) -> Result<Option<(Account, Option<Identity>)>, StorageError> {
        let settings = settings.clone();
        self.worker
            .run(move |db| accounts::set_settings(db, id, &settings))
    }

    fn switch_mailbox(
        &mut self,
        id: AccountId,
        settings: &ServerSettings,
        abandoned: &[OutboxId],
    ) -> Result<Option<MailboxSwitched>, StorageError> {
        let settings = settings.clone();
        let abandoned = abandoned.to_vec();
        self.worker
            .run(move |db| mailboxes::switch(db, id, &settings, &abandoned))
    }

    fn opened_mailbox(&self, id: AccountId) -> Result<Option<String>, StorageError> {
        self.worker.run(move |db| parked::opened(db, id))
    }

    fn set_opened_mailbox(&mut self, id: AccountId, opened: &str) -> Result<bool, StorageError> {
        let opened = opened.to_owned();
        self.worker
            .run(move |db| parked::set_opened(db, id, &opened))
    }

    fn restore_parked(&mut self, account: AccountId) -> Result<Vec<MessageSummary>, StorageError> {
        self.worker.run(move |db| parked::restore(db, account))
    }

    fn restore_calendar_sources(&mut self, account: AccountId) -> Result<bool, StorageError> {
        self.worker
            .run(move |db| parked::calendar_sources::restore(db, account))
    }

    fn account_removal_data(
        &self,
        account: &Account,
    ) -> Result<(fluxmail_proto::AccountRemovalData, Option<MessageId>), StorageError> {
        let id = account.id;
        let pop3 = matches!(
            account.settings,
            Some(fluxmail_proto::ServerSettings::Pop3(_))
        );
        self.worker.run(move |db| removal::data(db, id, pop3))
    }

    fn delete_account(&mut self, id: AccountId) -> Result<bool, StorageError> {
        self.worker.run(move |db| accounts::delete(db, id))
    }

    fn set_account_display_name(
        &mut self,
        id: AccountId,
        display_name: &str,
    ) -> Result<Option<Account>, StorageError> {
        let display_name = display_name.to_owned();
        self.worker
            .run(move |db| accounts::set_display_name(db, id, &display_name))
    }

    fn record_mail_sync(&mut self, account: AccountId, at: i64) -> Result<(), StorageError> {
        self.worker
            .run(move |db| accounts::record_sync(db, account, at))
    }

    fn set_account_sync_interval(
        &mut self,
        id: AccountId,
        interval_secs: Option<u32>,
    ) -> Result<Option<Account>, StorageError> {
        self.worker
            .run(move |db| accounts::set_sync_interval(db, id, interval_secs))
    }

    // Mailboxes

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
        let (replaced, alarm) = self
            .worker
            .run(move |db| mailboxes::replace(db, account, &listing))?;
        self.restored_alarm |= alarm;
        Ok(replaced)
    }

    fn insert_mailbox(
        &mut self,
        account: AccountId,
        record: &MailboxRecord,
    ) -> Result<StoredMailbox, StorageError> {
        let record = record.clone();
        self.worker
            .run(move |db| mailboxes::insert(db, account, &record))
    }

    fn restore_mailbox(
        &mut self,
        id: MailboxId,
        account: AccountId,
        record: &MailboxRecord,
        uid_validity: Option<u32>,
    ) -> Result<bool, StorageError> {
        let record = record.clone();
        self.worker
            .run(move |db| mailboxes::restore(db, id, account, &record, uid_validity))
    }

    fn create_local_mailbox(
        &mut self,
        account: AccountId,
        path: Vec<String>,
        role: MailboxRole,
    ) -> Result<StoredMailbox, StorageError> {
        self.worker
            .run(move |db| mailboxes::create_local(db, account, path, role))
    }

    fn update_mailbox(
        &mut self,
        id: MailboxId,
        update: &MailboxUpdate,
    ) -> Result<Option<StoredMailbox>, StorageError> {
        let update = update.clone();
        self.worker
            .run(move |db| mailboxes::update(db, id, &update))
    }

    fn delete_mailbox(&mut self, id: MailboxId) -> Result<Option<Vec<MessageId>>, StorageError> {
        self.worker.run(move |db| mailboxes::delete(db, id))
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

    fn set_mailbox_color(
        &mut self,
        id: MailboxId,
        color: Option<fluxmail_proto::MailboxColor>,
    ) -> Result<bool, StorageError> {
        let color = color.as_ref().map(convert::encode).transpose()?;
        self.worker.run(move |db| {
            db::exec(
                db,
                "UPDATE mailboxes SET color = ? WHERE id = ? AND color IS NOT ?",
                vec![color.clone().into(), id.get().into(), color.into()],
            )
            .map(|changed| changed != 0)
        })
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

    fn initialize_mailbox_uid_validity(
        &mut self,
        id: MailboxId,
        uid_validity: u32,
    ) -> Result<bool, StorageError> {
        self.worker
            .run(move |db| mailboxes::initialize_uid_validity(db, id, uid_validity))
    }

    fn reset_mailbox(
        &mut self,
        id: MailboxId,
        uid_validity: u32,
    ) -> Result<Vec<MessageId>, StorageError> {
        self.worker
            .run(move |db| mailboxes::reset(db, id, uid_validity))
    }

    fn clear_mailbox(&mut self, id: MailboxId) -> Result<Vec<MessageId>, StorageError> {
        self.worker.run(move |db| mailboxes::clear(db, id))
    }

    fn set_mailbox_sync_state(
        &mut self,
        id: MailboxId,
        state: Option<&str>,
    ) -> Result<bool, StorageError> {
        let state = state.map(str::to_owned);
        self.worker
            .run(move |db| mailboxes::set_sync_state(db, id, state.as_deref()))
    }

    fn set_mailbox_has_older(
        &mut self,
        id: MailboxId,
        has_older: bool,
    ) -> Result<bool, StorageError> {
        self.worker
            .run(move |db| mailboxes::set_has_older(db, id, has_older))
    }

    fn set_mailbox_history_from(&mut self, id: MailboxId, from: Uid) -> Result<bool, StorageError> {
        self.worker
            .run(move |db| mailboxes::set_history_from(db, id, from))
    }

    fn set_mailbox_access(
        &mut self,
        account: AccountId,
        access: &[MailboxAccess],
    ) -> Result<bool, StorageError> {
        let access = access.to_vec();
        self.worker
            .run(move |db| mailboxes::set_access(db, account, &access))
    }

    // Messages

    fn messages(
        &self,
        scope: MessageScope,
        before: Option<MessageId>,
        limit: u32,
    ) -> Result<Vec<MessageSummary>, StorageError> {
        self.worker
            .run(move |db| messages::page(db, scope, before, limit))
    }

    fn attachment_pending(
        &self,
        account: Option<AccountId>,
        before: Option<MessageId>,
        limit: u32,
    ) -> Result<Vec<MessageSummary>, StorageError> {
        self.worker
            .run(move |db| attachment_index::pending(db, account, before, limit))
    }

    fn attachment_generation(&self, message: MessageId) -> Result<Option<u64>, StorageError> {
        self.worker
            .run(move |db| attachment_index::generation(db, message))
    }

    fn attachment_token(&self, message: MessageId) -> Result<Option<u64>, StorageError> {
        self.worker
            .run(move |db| attachment_index::token(db, message))
    }

    fn index_attachments(
        &mut self,
        message: MessageId,
        token: Option<u64>,
        listing: AttachmentListing,
    ) -> Result<bool, StorageError> {
        self.worker
            .run(move |db| attachment_index::publish(db, message, token, listing))
    }

    fn retry_attachments(&mut self, account: Option<AccountId>) -> Result<(), StorageError> {
        self.worker
            .run(move |db| attachment_index::retry(db, account))
    }

    fn attachment_results(
        &self,
        filter: &AttachmentFilter,
        offset: u32,
        limit: u32,
    ) -> Result<AttachmentResults, StorageError> {
        let filter = filter.clone();
        self.worker
            .run(move |db| attachment_results::attachment_results(db, &filter, offset, limit, None))
    }

    fn message_files(
        &self,
        message: MessageId,
    ) -> Result<Option<fluxmail_proto::AttachmentMatch>, StorageError> {
        self.worker.run(move |db| {
            let mut page = attachment_results::attachment_results(
                db,
                &AttachmentFilter::default(),
                0,
                1,
                Some(message),
            )?;
            Ok(page.groups.pop())
        })
    }

    fn attachment_revision(&self) -> Result<u64, StorageError> {
        self.worker.run(attachment_index::source)
    }

    fn archive_coverage(
        &self,
        mailbox: MailboxId,
    ) -> Result<Option<ArchiveCoverage>, StorageError> {
        self.worker
            .run(move |db| attachment_archive::coverage(db, mailbox))
    }

    fn archive_attachments(
        &mut self,
        mailbox: MailboxId,
        coverage: &ArchiveCoverage,
        found: Vec<ArchivedFiles>,
    ) -> Result<bool, StorageError> {
        let coverage = coverage.clone();
        self.worker
            .run(move |db| attachment_archive::keep(db, mailbox, coverage, found))
    }

    fn archived_place(
        &self,
        id: fluxmail_proto::ArchivedId,
    ) -> Result<Option<(MailboxId, String)>, StorageError> {
        self.worker.run(move |db| attachment_archive::place(db, id))
    }

    fn forget_archived(&mut self, id: fluxmail_proto::ArchivedId) -> Result<(), StorageError> {
        self.worker
            .run(move |db| attachment_archive::forget(db, id))
    }

    fn archive_len(&self, account: AccountId) -> Result<u32, StorageError> {
        self.worker
            .run(move |db| attachment_archive::len(db, account))
    }

    fn clear_archive(&mut self, account: Option<AccountId>) -> Result<(), StorageError> {
        self.worker
            .run(move |db| attachment_archive::clear(db, account))
    }

    fn attachment_member(&self, source: &AttachmentRef) -> Result<bool, StorageError> {
        let source = source.clone();
        self.worker
            .run(move |db| attachment_usage::member(db, &source))
    }

    fn retain_attachment(
        &mut self,
        source: &AttachmentRef,
        data: Option<&[u8]>,
    ) -> Result<bool, StorageError> {
        let source = source.clone();
        let data = data.map(<[u8]>::to_vec);
        self.worker
            .run(move |db| attachment_usage::retain(db, source, data))
    }

    fn record_attachment_use(
        &mut self,
        message: MessageId,
        part: &PartId,
        generation: u64,
    ) -> Result<(), StorageError> {
        let source = AttachmentRef {
            message,
            part: part.clone(),
            generation,
        };
        self.worker
            .run(move |db| attachment_usage::record_use(db, source))
    }

    fn clear_attachment_history(
        &mut self,
        account: Option<AccountId>,
        now: i64,
    ) -> Result<(), StorageError> {
        self.worker
            .run(move |db| attachment_usage::clear(db, account, now))
    }

    fn track_attachment_send(
        &mut self,
        id: OutboxId,
        files: &[AttachmentRef],
    ) -> Result<(), StorageError> {
        let files = files.to_vec();
        self.worker
            .run(move |db| attachment_usage::track_send(db, id, files))
    }

    fn finish_attachment_send(&mut self, id: OutboxId) -> Result<bool, StorageError> {
        self.worker
            .run(move |db| attachment_usage::finish_send(db, id))
    }

    fn part_len(&self, message: MessageId, part: &PartId) -> Result<Option<u64>, StorageError> {
        let part = part.clone();
        self.worker
            .run(move |db| attachment_index::part_len(db, message, part))
    }

    fn body_len(&self, message: MessageId) -> Result<Option<u64>, StorageError> {
        self.worker
            .run(move |db| attachment_index::body_len(db, message))
    }

    fn contact_mail(
        &self,
        account: AccountId,
        after: MessageId,
        limit: u32,
    ) -> Result<Vec<MessageSummary>, StorageError> {
        self.worker
            .run(move |db| messages::contact_mail(db, account, after, limit))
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

    fn refs_by_remote(
        &self,
        mailbox: MailboxId,
        remote_ids: &[String],
    ) -> Result<Vec<MessageRef>, StorageError> {
        let remote_ids = remote_ids.to_vec();
        self.worker
            .run(move |db| messages::refs_by_remote(db, mailbox, &remote_ids))
    }

    fn refs_by_email_id(
        &self,
        account: AccountId,
        email_ids: &[String],
    ) -> Result<Vec<ObjectRef>, StorageError> {
        let email_ids = email_ids.to_vec();
        self.worker
            .run(move |db| messages::refs_by_email_id(db, account, &email_ids))
    }

    fn lowest_uid(&self, mailbox: MailboxId) -> Result<Option<Uid>, StorageError> {
        self.worker.run(move |db| messages::lowest_uid(db, mailbox))
    }

    fn oldest_remote_id(&self, mailbox: MailboxId) -> Result<Option<String>, StorageError> {
        self.worker
            .run(move |db| messages::oldest_remote_id(db, mailbox))
    }

    fn insert_arrivals(
        &mut self,
        mailbox: MailboxId,
        messages: Vec<NewMessage>,
        copied: &HashSet<Uid>,
    ) -> Result<Inserted, StorageError> {
        let copied = copied.clone();
        let (inserted, alarm) = self
            .worker
            .run(move |db| messages::insert(db, mailbox, messages, &copied, |_, _| Ok(())))?;
        self.restored_alarm |= alarm;
        Ok(inserted)
    }

    fn import_messages(
        &mut self,
        mailbox: MailboxId,
        messages: Vec<NewMessage>,
        texts: Vec<MessageText>,
        queue: Option<QueueImport>,
    ) -> Result<Inserted, StorageError> {
        let (inserted, alarm) = self.worker.run(move |db| {
            messages::insert(db, mailbox, messages, &HashSet::new(), |txn, inserted| {
                for (summary, text) in inserted.added.iter_mut().zip(&texts) {
                    if let Some(updated) = bodies::set_text_within(txn, summary.id, text)? {
                        *summary = updated;
                    }
                }
                if let Some(queue) = queue {
                    let ids: Vec<MessageId> =
                        inserted.added.iter().map(|summary| summary.id).collect();
                    queue::enqueue_within(txn, queue(&ids)?)?;
                }
                Ok(())
            })
        })?;
        self.restored_alarm |= alarm;
        Ok(inserted)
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

    fn mark_mailbox_read(
        &mut self,
        mailbox: MailboxId,
    ) -> Result<Vec<MessageSummary>, StorageError> {
        self.worker
            .run(move |db| messages::mark_mailbox_read(db, mailbox))
    }

    fn unread_messages(&self, scope: MessageScope) -> Result<Vec<MessageId>, StorageError> {
        self.worker.run(move |db| messages::unread_ids(db, scope))
    }

    fn set_keywords(
        &mut self,
        changes: &[(MessageId, Vec<String>)],
        dirty: bool,
    ) -> Result<Vec<MessageSummary>, StorageError> {
        let changes = changes.to_vec();
        self.worker
            .run(move |db| messages::set_keywords(db, &changes, dirty))
    }

    fn merge_flags(
        &mut self,
        server: &[(MessageId, MessageFlags, Vec<String>)],
    ) -> Result<Vec<MessageSummary>, StorageError> {
        let server = server.to_vec();
        self.worker
            .run(move |db| messages::merge_flags(db, &server))
    }

    fn rename_keywords(
        &mut self,
        account: AccountId,
        renamed: &[(String, String)],
    ) -> Result<Vec<MessageSummary>, StorageError> {
        let renamed = renamed.to_vec();
        self.worker
            .run(move |db| messages::rename_keywords(db, account, &renamed))
    }

    fn set_snoozed(
        &mut self,
        ids: &[MessageId],
        until: Option<i64>,
    ) -> Result<Vec<MessageSummary>, StorageError> {
        let ids = ids.to_vec();
        self.worker
            .run(move |db| messages::set_snoozed(db, &ids, until))
    }

    fn end_snoozes(
        &mut self,
        ids: &[MessageId],
        at: i64,
    ) -> Result<Vec<MessageSummary>, StorageError> {
        let ids = ids.to_vec();
        self.worker
            .run(move |db| messages::end_snoozes(db, &ids, at))
    }

    fn set_saved(&mut self, ids: &[MessageId], at: Option<i64>) -> Result<(), StorageError> {
        let ids = ids.to_vec();
        self.worker.run(move |db| messages::set_saved(db, &ids, at))
    }

    fn snoozed_until(&self, now: i64) -> Result<Vec<MessageId>, StorageError> {
        self.worker.run(move |db| messages::snoozed_until(db, now))
    }

    fn next_snooze(&self) -> Result<Option<i64>, StorageError> {
        self.worker.run(messages::next_snooze)
    }

    fn set_pinned(
        &mut self,
        ids: &[MessageId],
        pinned: bool,
    ) -> Result<Vec<MessageSummary>, StorageError> {
        let ids = ids.to_vec();
        self.worker
            .run(move |db| marks::set_pinned(db, &ids, pinned))
    }

    fn set_aside(
        &mut self,
        ids: &[MessageId],
        aside: bool,
    ) -> Result<Vec<MessageSummary>, StorageError> {
        let ids = ids.to_vec();
        self.worker.run(move |db| marks::set_aside(db, &ids, aside))
    }

    fn set_muted(
        &mut self,
        threads: &[ThreadId],
        muted: bool,
    ) -> Result<Vec<MessageSummary>, StorageError> {
        let threads = threads.to_vec();
        self.worker
            .run(move |db| marks::set_muted(db, &threads, muted))
    }

    fn set_screening(
        &mut self,
        ids: &[MessageId],
        screening: Screening,
    ) -> Result<Vec<MessageSummary>, StorageError> {
        let ids = ids.to_vec();
        self.worker
            .run(move |db| marks::set_screening(db, &ids, screening))
    }

    fn rescreen(
        &mut self,
        from: Screening,
        to: Screening,
        senders: Option<&[String]>,
    ) -> Result<Vec<MessageSummary>, StorageError> {
        let senders = senders.map(<[String]>::to_vec);
        self.worker
            .run(move |db| marks::rescreen(db, from, to, senders.as_deref()))
    }

    fn held_messages(&self) -> Result<Vec<MessageId>, StorageError> {
        self.worker.run(marks::held_messages)
    }

    fn blocked_messages(&self, account: AccountId) -> Result<Vec<MessageId>, StorageError> {
        self.worker
            .run(move |db| marks::blocked_messages(db, account))
    }

    fn reclaim_marks(
        &mut self,
        mailbox: MailboxId,
        message_ids: &[String],
    ) -> Result<Vec<MessageSummary>, StorageError> {
        let message_ids = message_ids.to_vec();
        self.worker
            .run(move |db| marks::reclaim(db, mailbox, &message_ids))
    }

    fn withheld_counts(&self) -> Result<Vec<(MailboxId, u32, u32)>, StorageError> {
        self.worker.run(marks::withheld_counts)
    }

    fn receipt_answered(&self, id: MessageId) -> Result<bool, StorageError> {
        self.worker.run(move |db| receipts::answered(db, id))
    }

    fn set_receipt_answered(&mut self, id: MessageId, answered: bool) -> Result<(), StorageError> {
        self.worker
            .run(move |db| receipts::set_answered(db, id, answered))
    }

    fn sender_policies(&self) -> Result<SenderPolicies, StorageError> {
        self.worker.run(marks::policies)
    }

    fn set_sender_screening(&mut self, since: Option<i64>) -> Result<(), StorageError> {
        self.worker
            .run(move |db| marks::set_sender_screening(db, since))
    }

    fn decide_senders(
        &mut self,
        senders: &[String],
        decision: Option<SenderDecision>,
    ) -> Result<(), StorageError> {
        let senders = senders.to_vec();
        self.worker
            .run(move |db| marks::decide(db, &senders, decision))
    }

    fn known_senders(
        &self,
        senders: &[String],
        arriving: &[MessageId],
    ) -> Result<Vec<String>, StorageError> {
        let (senders, arriving) = (senders.to_vec(), arriving.to_vec());
        self.worker
            .run(move |db| marks::known_senders(db, &senders, &arriving))
    }

    fn screened_senders(&self) -> Result<Vec<ScreenedSender>, StorageError> {
        self.worker.run(marks::screened_senders)
    }

    fn sender_groups(
        &self,
        scope: MessageScope,
        by: SenderGrouping,
        before: Option<SenderGroupCursor>,
        limit: u32,
    ) -> Result<Vec<SenderGroup>, StorageError> {
        self.worker
            .run(move |db| marks::sender_groups(db, scope, by, before, limit))
    }

    fn scope_page(
        &self,
        scope: MessageScope,
        pick: &ScopePick,
        after: Option<CorrespondenceCursor>,
        limit: u32,
    ) -> Result<Vec<MessageSummary>, StorageError> {
        let pick = pick.clone();
        self.worker
            .run(move |db| marks::listed::page(db, scope, &pick, after, limit))
    }

    fn scope_counts(
        &self,
        scope: MessageScope,
        pick: &ScopePick,
    ) -> Result<ScopeCounts, StorageError> {
        let pick = pick.clone();
        self.worker
            .run(move |db| marks::listed::counts(db, scope, &pick))
    }

    fn sender_copies(
        &self,
        senders: &[String],
        role: MailboxRole,
        after: Option<CorrespondenceCursor>,
        limit: u32,
    ) -> Result<Vec<MessageSummary>, StorageError> {
        let senders = senders.to_vec();
        self.worker
            .run(move |db| marks::listed::sender_copies(db, &senders, role, after, limit))
    }

    fn set_focused(
        &mut self,
        changes: &[(MessageId, Option<bool>)],
    ) -> Result<Vec<MessageSummary>, StorageError> {
        let changes = changes.to_vec();
        self.worker
            .run(move |db| messages::set_focused(db, &changes))
    }

    fn fill_attachment_flags(
        &mut self,
        changes: Vec<(MessageId, bool)>,
    ) -> Result<Vec<MessageId>, StorageError> {
        self.worker
            .run(move |db| messages::fill_attachment_flags(db, &changes))
    }

    fn fill_details(
        &mut self,
        read: &[(MessageId, NewMessage)],
    ) -> Result<Vec<MessageSummary>, StorageError> {
        let read = read.to_vec();
        self.worker.run(move |db| messages::fill_details(db, &read))
    }

    fn set_follow_ups(
        &mut self,
        changes: &[(MessageId, Option<fluxmail_proto::FollowUp>)],
    ) -> Result<Vec<MessageSummary>, StorageError> {
        let changes = changes.to_vec();
        self.worker
            .run(move |db| messages::set_follow_ups(db, &changes))
    }

    fn clear_dirty(&mut self, sent: &[DirtyMessage]) -> Result<(), StorageError> {
        let sent = sent.to_vec();
        self.worker.run(move |db| messages::clear_dirty(db, &sent))
    }

    fn delete_messages(&mut self, ids: &[MessageId]) -> Result<(), StorageError> {
        let ids = ids.to_vec();
        self.worker.run(move |db| messages::delete(db, &ids))
    }

    fn remove_synced_copies(
        &mut self,
        ids: &[MessageId],
    ) -> Result<Vec<MessageSummary>, StorageError> {
        let ids = ids.to_vec();
        let (changed, alarm) = self
            .worker
            .run(move |db| relocate::remove_synced_copies(db, &ids))?;
        self.restored_alarm |= alarm;
        Ok(changed)
    }

    fn take_restored_alarm(&mut self) -> bool {
        std::mem::take(&mut self.restored_alarm)
    }

    fn dirty_messages(&self, account: AccountId) -> Result<Vec<DirtyMessage>, StorageError> {
        self.worker.run(move |db| messages::dirty(db, account))
    }

    fn keep_on_transfer(&self, ids: &[MessageId]) -> Result<Vec<MessageId>, StorageError> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let ids: Vec<i64> = ids.iter().map(|id| id.get()).collect();
        self.worker
            .run(move |db| organizer::keep_on_transfer(db, &ids))
    }

    fn pending_accounts(&self, ids: &[MessageId]) -> Result<Vec<AccountId>, StorageError> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let ids: Vec<_> = ids.iter().map(|id| id.get()).collect();
        self.worker
            .run(move |db| messages::pending_accounts(db, &ids))
    }

    fn message_location(&self, id: MessageId) -> Result<Option<MessageLocation>, StorageError> {
        self.worker.run(move |db| messages::location(db, id))
    }

    fn message_links(&self, id: MessageId) -> Result<Option<ThreadLinks>, StorageError> {
        self.worker.run(move |db| messages::links(db, id))
    }

    fn direct_replies(
        &self,
        account: AccountId,
        original: &str,
    ) -> Result<Vec<MessageId>, StorageError> {
        let original = original.to_owned();
        self.worker
            .run(move |db| messages::direct_replies(db, account, &original))
    }

    fn messages_by_message_id(
        &self,
        mailbox: MailboxId,
        ids: &[&str],
    ) -> Result<std::collections::HashMap<String, Vec<MessageId>>, StorageError> {
        let ids: Vec<String> = ids.iter().map(|&id| id.to_owned()).collect();
        self.worker
            .run(move |db| messages::by_message_id(db, mailbox, &ids))
    }

    fn summaries(&self, ids: &[MessageId]) -> Result<Vec<MessageSummary>, StorageError> {
        let ids: Vec<i64> = ids.iter().map(|id| id.get()).collect();
        self.worker
            .run(move |db| messages::summaries_in_order(db, &ids))
    }

    fn move_messages(
        &mut self,
        ids: &[MessageId],
        to: MailboxId,
        pending: bool,
    ) -> Result<Relocated, StorageError> {
        let ids = ids.to_vec();
        let (done, alarm) = self
            .worker
            .run(move |db| relocate::move_messages(db, &ids, to, pending))?;
        self.restored_alarm |= alarm;
        Ok(done)
    }

    fn copy_messages(
        &mut self,
        ids: &[MessageId],
        to: MailboxId,
        pending: bool,
    ) -> Result<Vec<(MessageId, MessageSummary)>, StorageError> {
        let ids = ids.to_vec();
        self.worker
            .run(move |db| relocate::copy_messages(db, &ids, to, pending))
    }

    fn relocate_messages(&mut self, moves: &[Relocation]) -> Result<Relocated, StorageError> {
        let moves = moves.to_vec();
        let (done, alarm) = self.worker.run(move |db| relocate::relocate(db, &moves))?;
        self.restored_alarm |= alarm;
        Ok(done)
    }

    // Bodies and parts

    fn message_body(&self, id: MessageId) -> Result<Option<Vec<u8>>, StorageError> {
        self.worker.run(move |db| bodies::body(db, id))
    }

    fn set_message_body(
        &mut self,
        id: MessageId,
        raw: Vec<u8>,
        preview: String,
    ) -> Result<Option<MessageSummary>, StorageError> {
        self.worker
            .run(move |db| bodies::set_body(db, id, raw, preview))
    }

    fn set_message_text(
        &mut self,
        id: MessageId,
        text: &MessageText,
    ) -> Result<Option<MessageSummary>, StorageError> {
        let text = text.clone();
        self.worker.run(move |db| bodies::set_text(db, id, &text))
    }

    fn set_message_subject(
        &mut self,
        id: MessageId,
        subject: &str,
    ) -> Result<Option<MessageSummary>, StorageError> {
        let subject = subject.to_owned();
        self.worker
            .run(move |db| bodies::set_subject(db, id, &subject))
    }

    fn body_state(&self, id: MessageId) -> Result<Option<BodyState>, StorageError> {
        self.worker.run(move |db| bodies::state(db, id))
    }

    fn mail_originals(
        &self,
        scope: &fluxmail_proto::OriginalScope,
    ) -> Result<Vec<fluxmail_proto::MailOriginal>, StorageError> {
        let scope = scope.clone();
        self.worker.run(move |db| bodies::originals(db, scope))
    }

    fn unindexed_bodies(&self, limit: u32) -> Result<Vec<MessageId>, StorageError> {
        self.worker.run(move |db| bodies::unindexed(db, limit))
    }

    fn unpreviewed(
        &self,
        mailbox: MailboxId,
        before: Option<MessageId>,
        below: u32,
        limit: u32,
    ) -> Result<Vec<MessageId>, StorageError> {
        self.worker
            .run(move |db| bodies::unpreviewed(db, mailbox, before, below, limit))
    }

    fn message_structure(&self, id: MessageId) -> Result<Option<Vec<u8>>, StorageError> {
        self.worker.run(move |db| bodies::structure(db, id))
    }

    fn set_message_structure(
        &mut self,
        id: MessageId,
        structure: Vec<u8>,
    ) -> Result<bool, StorageError> {
        self.worker
            .run(move |db| bodies::set_structure(db, id, structure))
    }

    fn message_part(&self, id: MessageId, part: &PartId) -> Result<Option<Vec<u8>>, StorageError> {
        let part = part.clone();
        self.worker.run(move |db| bodies::part(db, id, &part))
    }

    fn set_message_part(
        &mut self,
        id: MessageId,
        part: &PartId,
        data: Vec<u8>,
    ) -> Result<bool, StorageError> {
        let part = part.clone();
        self.worker
            .run(move |db| bodies::set_part(db, id, &part, data))
    }

    fn prune_parts_for(
        &mut self,
        account: Option<AccountId>,
        max_bytes: u64,
    ) -> Result<u64, StorageError> {
        self.worker
            .run(move |db| bodies::prune_parts(db, account, max_bytes))
    }

    // Threads

    fn find_thread(
        &self,
        account: AccountId,
        links: &ThreadLinks,
    ) -> Result<Option<ThreadId>, StorageError> {
        let links = links.clone();
        self.worker
            .run(move |db| threads::find(db, account, &links))
    }

    fn threads(
        &self,
        scope: MessageScope,
        before: Option<ThreadId>,
        limit: u32,
    ) -> Result<Vec<ThreadSummary>, StorageError> {
        self.worker
            .run(move |db| threads::threads(db, scope, before, limit))
    }

    fn thread(&self, id: ThreadId) -> Result<Vec<MessageSummary>, StorageError> {
        self.worker.run(move |db| threads::thread(db, id))
    }

    fn thread_page(
        &self,
        id: ThreadId,
        exclude: MessageId,
        after: Option<(i64, MessageId)>,
        limit: u32,
    ) -> Result<Vec<MessageSummary>, StorageError> {
        self.worker
            .run(move |db| messages::thread_page(db, id, exclude, after, limit))
    }

    // Search

    fn search(
        &self,
        scope: SearchScope,
        criteria: &SearchCriteria,
        after: Option<(i64, MessageId)>,
        limit: u32,
    ) -> Result<Vec<MessageSummary>, StorageError> {
        let criteria = criteria.clone();
        self.worker
            .run(move |db| search::search(db, scope, &criteria, after, limit))
    }

    fn search_ids(
        &self,
        scope: SearchScope,
        criteria: &SearchCriteria,
    ) -> Result<Vec<MessageId>, StorageError> {
        let criteria = criteria.clone();
        self.worker
            .run(move |db| search::search_ids(db, scope, &criteria))
    }

    fn correspondence(
        &self,
        request: &fluxmail_proto::Correspondence,
        limit: u32,
    ) -> Result<Vec<MessageSummary>, StorageError> {
        let request = request.clone();
        self.worker
            .run(move |db| search::correspondence(db, &request, limit))
    }

    fn correspondence_stats(
        &self,
        people: &[Vec<String>],
    ) -> Result<Vec<fluxmail_proto::CorrespondenceStats>, StorageError> {
        let people = people.to_vec();
        self.worker
            .run(move |db| search::correspondence_stats(db, &people))
    }

    fn search_snippets(
        &self,
        criteria: &SearchCriteria,
        ids: &[MessageId],
    ) -> Result<Vec<(MessageId, String)>, StorageError> {
        let criteria = criteria.clone();
        let ids = ids.to_vec();
        self.worker
            .run(move |db| search::snippets(db, &criteria, &ids))
    }

    // Saved searches

    fn organizer(
        &self,
        request: &fluxmail_proto::OrganizerQuery,
    ) -> Result<fluxmail_proto::OrganizerPage, StorageError> {
        let request = request.clone();
        self.worker.run(move |db| organizer::page(db, &request))
    }

    fn task_labels(
        &self,
        account: AccountId,
        field: fluxmail_proto::TaskLabelField,
        text: &str,
    ) -> Result<Vec<String>, StorageError> {
        let text = text.to_owned();
        self.worker
            .run(move |db| organizer::task_labels(db, account, field, &text))
    }

    fn local_mail_coverage(
        &self,
        scope: fluxmail_proto::SearchScope,
    ) -> Result<fluxmail_proto::LocalMailCoverage, StorageError> {
        self.worker.run(move |db| organizer::coverage(db, scope))
    }

    fn next_task_reminder(&self) -> Result<Option<(MessageId, i64)>, StorageError> {
        self.worker.run(organizer::next_task_reminder)
    }

    fn message_record(
        &self,
        id: MessageId,
    ) -> Result<Option<fluxmail_proto::MessageRecord>, StorageError> {
        self.worker.run(move |db| organizer::record(db, id))
    }

    fn set_message_record(
        &mut self,
        id: MessageId,
        record: &fluxmail_proto::MessageRecord,
    ) -> Result<bool, StorageError> {
        let record = record.clone();
        self.worker.run(move |db| organizer::save(db, id, &record))
    }

    fn replace_message_records(
        &mut self,
        updates: &[(MessageId, MessageRecord, MessageRecord)],
    ) -> Result<bool, StorageError> {
        let updates = updates.to_vec();
        self.worker
            .run(move |db| organizer::replace_records(db, &updates))
    }

    fn subscription_target(
        &self,
        message: MessageId,
    ) -> Result<Option<(fluxmail_proto::SubscriptionKey, String)>, StorageError> {
        self.worker
            .run(move |db| organizer::subscription_target(db, message))
    }

    fn subscription_requested(
        &self,
        key: &fluxmail_proto::SubscriptionKey,
    ) -> Result<bool, StorageError> {
        let key = key.clone();
        self.worker
            .run(move |db| organizer::subscription_requested(db, key))
    }

    fn record_subscription_request(
        &mut self,
        message: MessageId,
        key: &fluxmail_proto::SubscriptionKey,
        opened: &str,
        at: i64,
    ) -> Result<bool, StorageError> {
        let key = key.clone();
        let opened = opened.to_owned();
        self.worker.run(move |db| {
            crate::db::write(db, |txn| {
                organizer::record_subscription_request(txn, message, &key, &opened, at)
            })
        })
    }

    fn protected_from_cleanup(
        &self,
        ids: &[MessageId],
        policy: fluxmail_proto::RetentionPolicy,
        cutoff: i64,
    ) -> Result<Vec<MessageId>, StorageError> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let ids: Vec<i64> = ids.iter().map(|id| id.get()).collect();
        self.worker
            .run(move |db| organizer::protected(db, &ids, policy, cutoff))
    }

    fn parked_record_count(&self, account: AccountId) -> Result<u32, StorageError> {
        self.worker
            .run(move |db| organizer::parked_record_count(db, account))
    }

    fn record_sources(
        &self,
        account: AccountId,
        links: Option<&[String]>,
        limit: u32,
    ) -> Result<Vec<fluxmail_engine::RecordSource>, StorageError> {
        let links = links.map(<[String]>::to_vec);
        self.worker
            .run(move |db| organizer::sources(db, account, links.as_deref(), limit))
    }

    fn add_message_records(
        &mut self,
        additions: &[fluxmail_engine::RecordChange],
    ) -> Result<Vec<MessageSummary>, StorageError> {
        let additions = additions.to_vec();
        self.worker
            .run(move |db| organizer::add_records(db, &additions))
    }

    fn attachment_cache_for(
        &self,
        account: Option<AccountId>,
    ) -> Result<fluxmail_proto::AttachmentCache, StorageError> {
        self.worker.run(move |db| organizer::cache(db, account))
    }

    fn saved_searches(&self) -> Result<Vec<SavedSearch>, StorageError> {
        self.worker.run(saved_searches::list)
    }

    fn insert_saved_search(
        &mut self,
        name: &str,
        search: &Search,
    ) -> Result<SavedSearch, StorageError> {
        let (name, search) = (name.to_owned(), search.clone());
        self.worker
            .run(move |db| saved_searches::insert(db, &name, &search))
    }

    fn update_saved_search(
        &mut self,
        id: SavedSearchId,
        name: &str,
        search: &Search,
    ) -> Result<Option<SavedSearch>, StorageError> {
        let (name, search) = (name.to_owned(), search.clone());
        self.worker
            .run(move |db| saved_searches::update(db, id, &name, &search))
    }

    fn delete_saved_search(&mut self, id: SavedSearchId) -> Result<bool, StorageError> {
        self.worker.run(move |db| saved_searches::delete(db, id))
    }

    // Tags

    fn tags(&self) -> Result<Vec<Tag>, StorageError> {
        self.worker.run(tags::list)
    }

    fn insert_tag(&mut self, name: &str, color: KeywordHue) -> Result<Tag, StorageError> {
        let name = name.to_owned();
        self.worker.run(move |db| tags::insert(db, &name, color))
    }

    fn update_tag(
        &mut self,
        id: TagId,
        name: &str,
        color: KeywordHue,
    ) -> Result<Option<Tag>, StorageError> {
        let name = name.to_owned();
        self.worker
            .run(move |db| tags::update(db, id, &name, color))
    }

    fn delete_tag(&mut self, id: TagId) -> Result<Option<Tag>, StorageError> {
        self.worker.run(move |db| tags::delete(db, id))
    }

    fn set_message_tags(
        &mut self,
        changes: &[(MessageId, Vec<TagId>)],
    ) -> Result<Vec<MessageSummary>, StorageError> {
        let changes = changes.to_vec();
        self.worker
            .run(move |db| tags::set_message_tags(db, &changes))
    }

    fn tagged_messages(&self, tag: TagId) -> Result<Vec<MessageSummary>, StorageError> {
        self.worker.run(move |db| tags::tagged_messages(db, tag))
    }

    fn keyword_messages(&self, keyword: &str) -> Result<Vec<MessageSummary>, StorageError> {
        let keyword = keyword.to_owned();
        self.worker
            .run(move |db| tags::keyword_messages(db, &keyword))
    }

    fn message_copies(&self, id: MessageId) -> Result<Vec<MessageSummary>, StorageError> {
        self.worker.run(move |db| messages::copies_of(db, id))
    }

    // Junk filter

    fn junk_filter(
        &self,
        account: AccountId,
        tokens: &[String],
    ) -> Result<JunkModel, StorageError> {
        let tokens = tokens.to_vec();
        self.worker.run(move |db| junk::get(db, account, &tokens))
    }

    fn set_junk_filter(&mut self, account: AccountId, enabled: bool) -> Result<bool, StorageError> {
        self.worker
            .run(move |db| junk::set_enabled(db, account, enabled))
    }

    fn junk_training(&self, message: MessageId) -> Result<Option<JunkTraining>, StorageError> {
        self.worker.run(move |db| junk::training(db, message))
    }

    fn train_junk(
        &mut self,
        account: AccountId,
        message: MessageId,
        junk: bool,
        tokens: &[String],
    ) -> Result<bool, StorageError> {
        let tokens = tokens.to_vec();
        self.worker
            .run(move |db| junk::train(db, account, message, junk, &tokens))
    }

    fn restore_junk_training(
        &mut self,
        account: AccountId,
        message: MessageId,
        earlier: Option<&JunkTraining>,
    ) -> Result<bool, StorageError> {
        let earlier = earlier.cloned();
        self.worker
            .run(move |db| junk::restore(db, account, message, earlier.as_ref()))
    }

    // POP3

    fn downloaded_uidls(&self, account: AccountId) -> Result<HashMap<String, i64>, StorageError> {
        self.worker.run(move |db| pop::downloaded(db, account))
    }

    fn mark_downloaded(
        &mut self,
        account: AccountId,
        uidls: &[String],
        at: i64,
    ) -> Result<(), StorageError> {
        let uidls = uidls.to_vec();
        self.worker
            .run(move |db| pop::mark(db, account, &uidls, at))
    }

    fn forget_downloaded(
        &mut self,
        account: AccountId,
        uidls: &[String],
    ) -> Result<(), StorageError> {
        let uidls = uidls.to_vec();
        self.worker.run(move |db| pop::forget(db, account, &uidls))
    }

    fn remote_ids_outside_trash(&self, account: AccountId) -> Result<Vec<String>, StorageError> {
        self.worker.run(move |db| pop::outside_trash(db, account))
    }

    fn move_maildrop(
        &mut self,
        id: AccountId,
        settings: &ServerSettings,
        rename: &MaildropRename,
    ) -> Result<Option<(Account, Option<Identity>)>, StorageError> {
        let (settings, rename) = (settings.clone(), rename.clone());
        self.worker
            .run(move |db| pop::move_maildrop(db, id, &settings, &rename))
    }

    // Pending operations

    fn enqueue_op(
        &mut self,
        account: AccountId,
        kind: OpKind,
        payload: Vec<u8>,
        queued_at: i64,
    ) -> Result<QueuedOp, StorageError> {
        self.worker
            .run(move |db| queue::enqueue(db, account, kind, payload, queued_at))
    }

    fn queued_ops(&self, account: AccountId) -> Result<Vec<QueuedOp>, StorageError> {
        self.worker.run(move |db| queue::list(db, account))
    }

    fn replace_op_payload(&mut self, id: OpId, payload: Vec<u8>) -> Result<bool, StorageError> {
        self.worker
            .run(move |db| queue::replace_payload(db, id, payload))
    }

    fn fail_op(&mut self, id: OpId, failure: &str) -> Result<bool, StorageError> {
        let failure = failure.to_owned();
        self.worker.run(move |db| queue::fail(db, id, &failure))
    }

    fn set_op_mark(&mut self, id: OpId, mark: Vec<u8>) -> Result<bool, StorageError> {
        self.worker.run(move |db| queue::set_mark(db, id, mark))
    }

    fn op_mark(&self, id: OpId) -> Result<Option<Vec<u8>>, StorageError> {
        self.worker.run(move |db| queue::mark(db, id))
    }

    fn finish_op(&mut self, id: OpId) -> Result<bool, StorageError> {
        self.worker.run(move |db| queue::finish(db, id))
    }

    fn discard_op(&mut self, id: OpId) -> Result<bool, StorageError> {
        self.worker.run(move |db| queue::discard(db, id))
    }

    // Identities

    fn identities(&self, account: Option<AccountId>) -> Result<Vec<Identity>, StorageError> {
        self.worker.run(move |db| identities::list(db, account))
    }

    fn bind_server_identity(
        &mut self,
        id: IdentityId,
        remote_id: &str,
    ) -> Result<(), StorageError> {
        let remote_id = remote_id.to_owned();
        self.worker.run(move |db| {
            db::exec(
                db,
                "UPDATE identities SET remote_id = ? WHERE id = ?",
                vec![remote_id.into(), id.get().into()],
            )
            .map(|_| ())
        })
    }

    fn identity(&self, id: IdentityId) -> Result<Option<Identity>, StorageError> {
        self.worker.run(move |db| identities::get(db, id))
    }

    fn insert_identity(
        &mut self,
        account: AccountId,
        fields: &IdentityFields,
    ) -> Result<Identity, StorageError> {
        let fields = fields.clone();
        self.worker
            .run(move |db| identities::insert(db, account, &fields))
    }

    fn update_identity(
        &mut self,
        id: IdentityId,
        fields: &IdentityFields,
    ) -> Result<Option<Identity>, StorageError> {
        let fields = fields.clone();
        self.worker
            .run(move |db| identities::update(db, id, &fields))
    }

    fn delete_identity(&mut self, id: IdentityId) -> Result<bool, StorageError> {
        self.worker.run(move |db| identities::delete(db, id))
    }

    fn dkim_setup(&self, identity: IdentityId) -> Result<Option<DkimSetup>, StorageError> {
        self.worker.run(move |db| dkim::get(db, identity))
    }

    fn dkim_setups(&self, account: AccountId) -> Result<Vec<DkimSetup>, StorageError> {
        self.worker.run(move |db| dkim::list(db, account))
    }

    fn put_dkim_setup(&mut self, setup: &DkimSetup) -> Result<bool, StorageError> {
        let setup = setup.clone();
        self.worker.run(move |db| dkim::put(db, &setup))
    }

    fn delete_dkim_setup(&mut self, identity: IdentityId) -> Result<bool, StorageError> {
        self.worker.run(move |db| dkim::delete(db, identity))
    }

    // Outbox

    fn enqueue_recorded(
        &mut self,
        new: NewOutbox,
        copies: Vec<NewCopy>,
        dispatch: Option<fluxmail_engine::InvitationDispatch>,
        supersedes: Option<OutboxId>,
        meeting: Option<fluxmail_engine::InvitationProof>,
        merge: Option<fluxmail_engine::NewMerge>,
    ) -> Result<OutboxEntry, StorageError> {
        self.worker
            .run(move |db| outbox::enqueue(db, new, copies, dispatch, supersedes, meeting, merge))
    }

    fn merge_history(
        &self,
        account: AccountId,
        mailbox: &str,
        before: Option<OutboxId>,
    ) -> Result<Option<fluxmail_proto::MergeHistory>, StorageError> {
        let mailbox = mailbox.to_owned();
        self.worker
            .run(move |db| merge::history(db, account, &mailbox, before))
    }

    fn confirm_merge(
        &mut self,
        account: AccountId,
        mailbox: &str,
        id: OutboxId,
        previous: Option<i64>,
        confirmed_at: Option<i64>,
    ) -> Result<bool, StorageError> {
        let mailbox = mailbox.to_owned();
        self.worker
            .run(move |db| merge::confirm(db, account, &mailbox, id, previous, confirmed_at))
    }

    fn outbox_copy_raw(
        &self,
        id: OutboxId,
        recipient: &str,
    ) -> Result<Option<Vec<u8>>, StorageError> {
        let recipient = recipient.to_owned();
        self.worker
            .run(move |db| outbox::copy_raw(db, id, &recipient))
    }

    fn set_outbox_copy(
        &mut self,
        id: OutboxId,
        recipient: &str,
        state: &CopyState,
    ) -> Result<Option<OutboxEntry>, StorageError> {
        let recipient = recipient.to_owned();
        let state = state.clone();
        self.worker
            .run(move |db| outbox::set_copy(db, id, &recipient, &state))
    }

    fn outbox(&self, account: Option<AccountId>) -> Result<Vec<OutboxEntry>, StorageError> {
        self.worker.run(move |db| outbox::list(db, account))
    }

    fn outbox_entry(&self, id: OutboxId) -> Result<Option<OutboxEntry>, StorageError> {
        self.worker.run(move |db| outbox::get(db, id))
    }

    fn outbox_raw(&self, id: OutboxId) -> Result<Option<Vec<u8>>, StorageError> {
        self.worker.run(move |db| outbox::raw(db, id))
    }

    fn set_outbox_progress(
        &mut self,
        id: OutboxId,
        state: Option<&OutboxState>,
        phase: Option<&OutboxPhase>,
    ) -> Result<Option<OutboxEntry>, StorageError> {
        let state = state.cloned();
        let phase = phase.cloned();
        self.worker
            .run(move |db| outbox::set_progress(db, id, state.as_ref(), phase.as_ref()))
    }

    fn set_outbox_recipients(
        &mut self,
        id: OutboxId,
        recipients: &[String],
    ) -> Result<Option<OutboxEntry>, StorageError> {
        let recipients = recipients.to_vec();
        self.worker
            .run(move |db| outbox::set_recipients(db, id, &recipients))
    }

    fn set_outbox_filing(
        &mut self,
        id: OutboxId,
        filing: Option<fluxmail_engine::Filing>,
    ) -> Result<bool, StorageError> {
        self.worker
            .run(move |db| outbox::set_filing(db, id, filing))
    }

    fn set_outbox_uncertain(&mut self, id: OutboxId) -> Result<(), StorageError> {
        self.worker.run(move |db| outbox::set_uncertain(db, id))
    }

    fn sent_elsewhere(&self, original: MessageId) -> Result<Vec<OutboxId>, StorageError> {
        self.worker
            .run(move |db| outbox::sent_elsewhere(db, original))
    }

    fn finish_outbox(
        &mut self,
        id: OutboxId,
        status: fluxmail_proto::MergeStatus,
    ) -> Result<bool, StorageError> {
        self.worker.run(move |db| merge::finish(db, id, status))
    }

    // Keys

    fn keys(&self) -> Result<Vec<KeyInfo>, StorageError> {
        self.worker.run(keys::list)
    }

    fn key(&self, id: KeyId) -> Result<Option<HeldKey>, StorageError> {
        self.worker.run(move |db| keys::get(db, id))
    }

    fn key_by_fingerprint(
        &self,
        scheme: CryptoScheme,
        fingerprint: &str,
    ) -> Result<Option<HeldKey>, StorageError> {
        let fingerprint = fingerprint.to_owned();
        self.worker
            .run(move |db| keys::by_fingerprint(db, scheme, &fingerprint))
    }

    fn keys_for_address(
        &self,
        address: &str,
        scheme: Option<CryptoScheme>,
    ) -> Result<Vec<HeldKey>, StorageError> {
        let address = address.to_owned();
        self.worker
            .run(move |db| keys::for_address(db, &address, scheme))
    }

    fn put_key(&mut self, key: NewKey) -> Result<HeldKey, StorageError> {
        self.worker.run(move |db| keys::put(db, key))
    }

    fn replace_key(&mut self, id: KeyId, key: NewKey) -> Result<Option<HeldKey>, StorageError> {
        self.worker.run(move |db| keys::replace(db, id, key))
    }

    fn delete_key(&mut self, id: KeyId) -> Result<bool, StorageError> {
        self.worker.run(move |db| keys::delete(db, id))
    }

    fn autocrypt_peer(
        &self,
        account: AccountId,
        address: &str,
    ) -> Result<Option<AutocryptPeer>, StorageError> {
        let address = address.to_owned();
        self.worker
            .run(move |db| keys::get_peer(db, account, &address))
    }

    fn put_autocrypt_peer(&mut self, peer: &AutocryptPeer) -> Result<(), StorageError> {
        let peer = peer.clone();
        self.worker.run(move |db| keys::put_peer(db, &peer))
    }

    fn set_key_verified(
        &mut self,
        id: KeyId,
        verified_at: Option<i64>,
    ) -> Result<Option<HeldKey>, StorageError> {
        self.worker
            .run(move |db| keys::set_verified(db, id, verified_at))
    }

    fn autocrypt_prefer_encrypt(&self, account: AccountId) -> Result<bool, StorageError> {
        self.worker
            .run(move |db| keys::prefers_encryption(db, account))
    }

    fn set_autocrypt_prefer_encrypt(
        &mut self,
        account: AccountId,
        prefer_encrypt: bool,
    ) -> Result<bool, StorageError> {
        self.worker
            .run(move |db| keys::set_prefers_encryption(db, account, prefer_encrypt))
    }

    // Network

    fn network(&self) -> Result<StoredNetwork, StorageError> {
        self.worker.run(network::read)
    }

    fn set_proxy(&mut self, proxy: Option<&Proxy>) -> Result<(), StorageError> {
        let proxy = proxy.cloned();
        self.worker
            .run(move |db| network::set_proxy(db, proxy.as_ref()))
    }

    fn put_authority(&mut self, authority: &Authority) -> Result<(), StorageError> {
        let authority = authority.clone();
        self.worker
            .run(move |db| network::put_authority(db, &authority))
    }

    fn delete_authority(&mut self, sha256: &str) -> Result<bool, StorageError> {
        let sha256 = sha256.to_owned();
        self.worker
            .run(move |db| network::delete_authority(db, &sha256))
    }

    fn put_pin(&mut self, pin: &CertificatePin) -> Result<(), StorageError> {
        let pin = pin.clone();
        self.worker.run(move |db| network::put_pin(db, &pin))
    }

    fn delete_pin(&mut self, host: &str, port: u16) -> Result<bool, StorageError> {
        let host = host.to_owned();
        self.worker
            .run(move |db| network::delete_pin(db, &host, port))
    }

    // Local rules and receipts

    fn local_rules(&self, account: AccountId) -> Result<LocalRules, StorageError> {
        self.worker.run(move |db| local_rules::get(db, account))
    }

    fn set_local_rules(
        &mut self,
        account: AccountId,
        rules: &LocalRules,
    ) -> Result<bool, StorageError> {
        let rules = rules.clone();
        self.worker
            .run(move |db| local_rules::set(db, account, &rules))
    }

    fn vacation_reply_sent(
        &self,
        account: AccountId,
        sender: &str,
    ) -> Result<Option<i64>, StorageError> {
        let sender = sender.to_owned();
        self.worker
            .run(move |db| local_rules::reply_sent(db, account, &sender))
    }

    fn record_vacation_reply(
        &mut self,
        account: AccountId,
        sender: &str,
        at: i64,
    ) -> Result<(), StorageError> {
        let sender = sender.to_owned();
        self.worker
            .run(move |db| local_rules::record_reply(db, account, &sender, at))
    }

    fn clear_vacation_replies(&mut self, account: AccountId) -> Result<(), StorageError> {
        self.worker
            .run(move |db| local_rules::clear_replies(db, account))
    }

    fn duplicate_seen(&self, account: AccountId, key: &str) -> Result<Option<i64>, StorageError> {
        let key = key.to_owned();
        self.worker
            .run(move |db| local_rules::duplicate_seen(db, account, &key))
    }

    fn record_duplicate(
        &mut self,
        account: AccountId,
        key: &str,
        at: i64,
    ) -> Result<(), StorageError> {
        let key = key.to_owned();
        self.worker
            .run(move |db| local_rules::record_duplicate(db, account, &key, at))
    }

    fn receipt_policy(&self, account: AccountId) -> Result<ReceiptPolicy, StorageError> {
        self.worker.run(move |db| local_rules::policy(db, account))
    }

    fn set_receipt_policy(
        &mut self,
        account: AccountId,
        policy: ReceiptPolicy,
    ) -> Result<bool, StorageError> {
        self.worker
            .run(move |db| local_rules::set_policy(db, account, policy))
    }

    fn delete_pin_digest(
        &mut self,
        host: &str,
        port: u16,
        sha256: &str,
    ) -> Result<bool, StorageError> {
        let (host, sha256) = (host.to_owned(), sha256.to_owned());
        self.worker
            .run(move |db| network::delete_pin_digest(db, &host, port, &sha256))
    }

    fn set_network_options(&mut self, options: &NetworkOptions) -> Result<(), StorageError> {
        let options = options.clone();
        self.worker
            .run(move |db| network::set_options(db, &options))
    }

    fn set_account_proxy(
        &mut self,
        account: AccountId,
        route: Option<&ProxyRoute>,
    ) -> Result<(), StorageError> {
        let route = route.cloned();
        self.worker
            .run(move |db| network::set_account_proxy(db, account, route.as_ref()))
    }

    fn smime_trust(&self) -> Result<StoredSmimeTrust, StorageError> {
        self.worker.run(smime::read)
    }

    fn put_smime_authority(&mut self, authority: &Authority) -> Result<(), StorageError> {
        let authority = authority.clone();
        self.worker
            .run(move |db| smime::put_authority(db, &authority))
    }

    fn delete_smime_authority(&mut self, sha256: &str) -> Result<bool, StorageError> {
        let sha256 = sha256.to_owned();
        self.worker
            .run(move |db| smime::delete_authority(db, &sha256))
    }

    fn put_smime_trust(&mut self, trust: &TrustedCertificate) -> Result<(), StorageError> {
        let trust = trust.clone();
        self.worker.run(move |db| smime::put_trust(db, &trust))
    }

    fn delete_smime_trust(
        &mut self,
        fingerprint: &str,
        address: &str,
    ) -> Result<bool, StorageError> {
        let (fingerprint, address) = (fingerprint.to_owned(), address.to_owned());
        self.worker
            .run(move |db| smime::delete_trust(db, &fingerprint, &address))
    }

    fn remote_content_rules(&self) -> Result<Vec<RemoteContentRule>, StorageError> {
        self.worker.run(remote_content::read)
    }

    fn put_remote_content_rule(&mut self, rule: &RemoteContentRule) -> Result<bool, StorageError> {
        let rule = rule.clone();
        self.worker.run(move |db| remote_content::put(db, &rule))
    }

    fn delete_remote_content_rule(
        &mut self,
        rule: &RemoteContentRule,
    ) -> Result<bool, StorageError> {
        let rule = rule.clone();
        self.worker.run(move |db| remote_content::delete(db, &rule))
    }

    fn directories(&self) -> Result<Vec<Directory>, StorageError> {
        self.worker.run(smime::directories)
    }

    fn directory(&self, id: DirectoryId) -> Result<Option<Directory>, StorageError> {
        self.worker.run(move |db| smime::get_directory(db, id))
    }

    fn insert_directory(&mut self, fields: &DirectoryFields) -> Result<Directory, StorageError> {
        let fields = fields.clone();
        self.worker
            .run(move |db| smime::insert_directory(db, &fields))
    }

    fn delete_directory(&mut self, id: DirectoryId) -> Result<bool, StorageError> {
        self.worker.run(move |db| smime::delete_directory(db, id))
    }

    // Calendar invitations

    fn invitation(
        &self,
        account: AccountId,
        uid: &str,
        instance: &str,
    ) -> Result<Option<InvitationRecord>, StorageError> {
        let (uid, instance) = (uid.to_owned(), instance.to_owned());
        self.worker
            .run(move |db| invitations::get(db, account, &uid, &instance))
    }

    fn put_invitation(&mut self, record: &InvitationRecord) -> Result<bool, StorageError> {
        let record = record.clone();
        self.worker.run(move |db| invitations::put(db, &record))
    }

    fn invitation_proof(
        &self,
        account: AccountId,
        uid: &str,
        instance: &str,
    ) -> Result<Option<fluxmail_engine::InvitationProof>, StorageError> {
        let (uid, instance) = (uid.to_owned(), instance.to_owned());
        self.worker
            .run(move |db| invitations::proof(db, account, &uid, &instance))
    }

    fn forget_invitation_proof(
        &mut self,
        account: AccountId,
        uid: &str,
    ) -> Result<(), StorageError> {
        let uid = uid.to_owned();
        self.worker
            .run(move |db| invitations::forget_proof(db, account, &uid))
    }

    fn confirm_invitation(
        &mut self,
        record: &InvitationRecord,
        proof: fluxmail_engine::InvitationProof,
    ) -> Result<bool, StorageError> {
        let record = record.clone();
        self.worker
            .run(move |db| invitations::confirm(db, &record, proof))
    }

    fn calendar_holds(&self, now: i64) -> Result<Vec<fluxmail_proto::CalendarHold>, StorageError> {
        self.worker.run(move |db| calendar::calendar_holds(db, now))
    }

    fn change_calendar_hold(
        &mut self,
        now: i64,
        expected: Option<&fluxmail_proto::CalendarHold>,
        next: Option<&fluxmail_proto::CalendarHold>,
    ) -> Result<bool, StorageError> {
        let expected = expected.cloned();
        let next = next.cloned();
        self.worker.run(move |db| {
            calendar::change_calendar_hold(db, now, expected.as_ref(), next.as_ref())
        })
    }

    fn calendars(&self) -> Result<Vec<Calendar>, StorageError> {
        self.worker.run(calendar::calendars)
    }

    fn insert_calendar(
        &mut self,
        name: &str,
        color: KeywordHue,
        kind: CalendarKind,
        account: Option<AccountId>,
        enabled: bool,
    ) -> Result<Calendar, StorageError> {
        let name = name.to_owned();
        self.worker
            .run(move |db| calendar::insert_calendar(db, &name, color, kind, account, enabled))
    }

    fn update_calendar(&mut self, calendar: &Calendar) -> Result<bool, StorageError> {
        let calendar = calendar.clone();
        self.worker
            .run(move |db| calendar::update_calendar(db, &calendar))
    }

    fn delete_calendar(&mut self, id: CalendarId) -> Result<bool, StorageError> {
        self.worker.run(move |db| calendar::delete_calendar(db, id))
    }

    fn calendar_event(&self, id: CalendarEventId) -> Result<Option<CalendarEvent>, StorageError> {
        self.worker.run(move |db| calendar::calendar_event(db, id))
    }

    fn calendar_event_by_uid(
        &self,
        calendar: CalendarId,
        uid: &str,
    ) -> Result<Option<CalendarEvent>, StorageError> {
        let uid = uid.to_owned();
        self.worker
            .run(move |db| calendar::calendar_event_by_uid(db, calendar, &uid))
    }

    fn calendar_events(&self, from: i64, to: i64) -> Result<Vec<CalendarEvent>, StorageError> {
        self.worker
            .run(move |db| calendar::calendar_events(db, from, to))
    }

    fn apply_calendar_schedule(
        &mut self,
        changes: &[fluxmail_proto::ScheduleChange],
    ) -> Result<bool, StorageError> {
        let changes = changes.to_vec();
        self.worker
            .run(move |db| calendar::apply_schedule(db, &changes))
    }

    fn import_calendar_events(&mut self, events: &[CalendarEvent]) -> Result<(), StorageError> {
        let events = events.to_vec();
        self.worker
            .run(move |db| calendar::import_events(db, &events))
    }

    fn insert_calendar_event_with_reminders(
        &mut self,
        event: &CalendarEvent,
        fires: &[fluxmail_engine::CalendarReminderFire],
    ) -> Result<CalendarEvent, StorageError> {
        let event = event.clone();
        let fires = fires.to_vec();
        self.worker
            .run(move |db| calendar::insert_calendar_event(db, &event, &fires))
    }

    fn update_calendar_event(&mut self, event: &CalendarEvent) -> Result<bool, StorageError> {
        let event = event.clone();
        self.worker
            .run(move |db| calendar::update_calendar_event(db, &event))
    }

    fn delete_calendar_event_with_reminders(
        &mut self,
        id: CalendarEventId,
    ) -> Result<Option<Vec<fluxmail_engine::CalendarReminderFire>>, StorageError> {
        self.worker
            .run(move |db| calendar::delete_calendar_event(db, id))
    }

    fn calendar_reminder_fired(
        &self,
        event: CalendarEventId,
        occurrence: i64,
        minutes_before: u32,
    ) -> Result<bool, StorageError> {
        self.worker
            .run(move |db| calendar::calendar_reminder_fired(db, event, occurrence, minutes_before))
    }

    fn save_calendar_reminder(
        &mut self,
        event: CalendarEventId,
        fire: fluxmail_engine::CalendarReminderFire,
        previous: Option<&str>,
    ) -> Result<bool, StorageError> {
        let previous = previous.map(str::to_owned);
        self.worker
            .run(move |db| calendar::save_calendar_reminder(db, event, &fire, previous.as_deref()))
    }

    fn calendar_reminder_by_token(
        &self,
        token: &str,
    ) -> Result<Option<(CalendarEventId, fluxmail_engine::CalendarReminderFire)>, StorageError>
    {
        let token = token.to_owned();
        self.worker
            .run(move |db| calendar::calendar_reminder_by_token(db, &token))
    }

    fn snoozed_calendar_reminders(
        &self,
    ) -> Result<Vec<(CalendarEventId, fluxmail_engine::CalendarReminderFire)>, StorageError> {
        self.worker.run(calendar::snoozed_calendar_reminders)
    }

    fn contacts(&self, terms: &[String]) -> Result<Vec<StoredContact>, StorageError> {
        let terms = terms.to_vec();
        self.worker.run(move |db| contacts::contacts(db, &terms))
    }

    fn contact_candidates(&self, searchable: bool) -> Result<Vec<ContactCandidate>, StorageError> {
        self.worker
            .run(move |db| contacts::contact_candidates(db, searchable))
    }

    fn contacts_by_email(&self, address: &str) -> Result<Vec<StoredContact>, StorageError> {
        let address = address.to_owned();
        self.worker
            .run(move |db| contacts::contacts_by_email(db, &address))
    }

    fn contact_groups(&self) -> Result<Vec<StoredContact>, StorageError> {
        self.worker.run(contacts::contact_groups)
    }

    fn contact(&self, id: ContactId) -> Result<Option<StoredContact>, StorageError> {
        self.worker.run(move |db| contacts::contact(db, id))
    }

    fn insert_contact(&mut self, contact: &StoredContact) -> Result<ContactId, StorageError> {
        let contact = contact.clone();
        self.worker
            .run(move |db| contacts::insert_contact(db, &contact))
    }

    fn update_contact(&mut self, contact: &StoredContact) -> Result<bool, StorageError> {
        let contact = contact.clone();
        self.worker
            .run(move |db| contacts::update_contact(db, &contact))
    }

    fn import_contact_roster(
        &mut self,
        writes: Vec<fluxmail_engine::ContactRosterWrite>,
    ) -> Result<(), StorageError> {
        self.worker
            .run(move |db| contacts::import_contact_roster(db, writes))
    }

    fn replace_contact_with_recovery(
        &mut self,
        remote: &StoredContact,
        recovery: &StoredContact,
    ) -> Result<(), StorageError> {
        let remote = remote.clone();
        let recovery = recovery.clone();
        self.worker
            .run(move |db| contacts::replace_contact_with_recovery(db, &remote, &recovery))
    }

    fn delete_contact(&mut self, id: ContactId) -> Result<bool, StorageError> {
        self.worker.run(move |db| contacts::delete_contact(db, id))
    }

    fn book_contacts(
        &self,
        account: AccountId,
        book: &str,
    ) -> Result<Vec<StoredContact>, StorageError> {
        let book = book.to_owned();
        self.worker
            .run(move |db| contacts::book_contacts(db, account, &book))
    }

    fn address_books(&self, account: AccountId) -> Result<Vec<StoredAddressBook>, StorageError> {
        self.worker
            .run(move |db| contacts::address_books(db, account))
    }

    fn put_address_book(&mut self, book: &StoredAddressBook) -> Result<(), StorageError> {
        let book = book.clone();
        self.worker
            .run(move |db| contacts::put_address_book(db, &book))
    }

    fn delete_address_book(&mut self, account: AccountId, href: &str) -> Result<(), StorageError> {
        let href = href.to_owned();
        self.worker
            .run(move |db| contacts::delete_address_book(db, account, &href))
    }

    fn card_dav(&self, account: AccountId) -> Result<Option<CardDavSettings>, StorageError> {
        self.worker.run(move |db| contacts::card_dav(db, account))
    }

    fn set_card_dav(
        &mut self,
        account: AccountId,
        settings: Option<&CardDavSettings>,
    ) -> Result<(), StorageError> {
        let settings = settings.cloned();
        self.worker
            .run(move |db| contacts::set_card_dav(db, account, settings.as_ref()))
    }

    fn keyservers(&self) -> Result<Option<Vec<Keyserver>>, StorageError> {
        self.worker.run(key_publications::keyservers)
    }

    fn set_keyservers(&mut self, servers: &[Keyserver]) -> Result<(), StorageError> {
        let servers = servers.to_vec();
        self.worker
            .run(move |db| key_publications::set_keyservers(db, &servers))
    }

    fn key_publications(&self) -> Result<Vec<KeyPublication>, StorageError> {
        self.worker.run(key_publications::list)
    }

    fn put_key_publication(&mut self, publication: &KeyPublication) -> Result<(), StorageError> {
        let publication = publication.clone();
        self.worker
            .run(move |db| key_publications::put(db, &publication))
    }

    // Message templates

    fn templates(&self) -> Result<Vec<fluxmail_proto::Template>, StorageError> {
        self.worker.run(templates::list)
    }

    fn template(
        &self,
        id: fluxmail_proto::TemplateId,
    ) -> Result<Option<fluxmail_proto::Template>, StorageError> {
        self.worker.run(move |db| templates::get(db, id))
    }

    fn insert_template(
        &mut self,
        name: &str,
        draft: &fluxmail_proto::TemplateDraft,
    ) -> Result<fluxmail_proto::Template, StorageError> {
        let (name, draft) = (name.to_owned(), draft.clone());
        self.worker
            .run(move |db| templates::insert(db, &name, &draft))
    }

    fn update_template(
        &mut self,
        id: fluxmail_proto::TemplateId,
        name: &str,
        draft: &fluxmail_proto::TemplateDraft,
    ) -> Result<Option<fluxmail_proto::Template>, StorageError> {
        let (name, draft) = (name.to_owned(), draft.clone());
        self.worker
            .run(move |db| templates::update(db, id, &name, &draft))
    }

    fn delete_template(&mut self, id: fluxmail_proto::TemplateId) -> Result<bool, StorageError> {
        self.worker.run(move |db| templates::delete(db, id))
    }

    // Reply reminders

    fn reply_reminders(&self) -> Result<Vec<fluxmail_proto::ReplyReminder>, StorageError> {
        self.worker.run(reminders::list)
    }

    fn put_reply_reminder_for(
        &mut self,
        reminder: &fluxmail_proto::ReplyReminder,
        required: Option<&[String]>,
    ) -> Result<(), StorageError> {
        let reminder = *reminder;
        let required = required.map(<[String]>::to_vec);
        self.worker
            .run(move |db| reminders::put(db, &reminder, required.as_deref()))
    }

    fn required_replies(&self, message: MessageId) -> Result<Vec<String>, StorageError> {
        self.worker.run(move |db| reminders::required(db, message))
    }

    fn delete_reply_reminder(&mut self, message: MessageId) -> Result<bool, StorageError> {
        self.worker.run(move |db| reminders::delete(db, message))
    }

    fn reminded_messages(&self, messages: &[MessageId]) -> Result<Vec<MessageId>, StorageError> {
        let messages = messages.to_vec();
        self.worker.run(move |db| reminders::among(db, &messages))
    }

    // Retention policies

    fn retention_policies(&self) -> Result<Vec<fluxmail_proto::RetentionPolicy>, StorageError> {
        self.worker.run(retention::list)
    }

    fn put_retention_policy(
        &mut self,
        policy: &fluxmail_proto::RetentionPolicy,
    ) -> Result<(), StorageError> {
        let policy = *policy;
        self.worker.run(move |db| retention::put(db, &policy))
    }

    fn delete_retention_policy(&mut self, mailbox: MailboxId) -> Result<bool, StorageError> {
        self.worker.run(move |db| retention::delete(db, mailbox))
    }

    fn mailbox_notifications(&self) -> Result<Vec<(MailboxId, bool)>, StorageError> {
        self.worker.run(notifications::mailbox_notifications)
    }

    fn set_mailbox_notification(
        &mut self,
        mailbox: MailboxId,
        notify: Option<bool>,
    ) -> Result<bool, StorageError> {
        self.worker
            .run(move |db| notifications::set_mailbox_notification(db, mailbox, notify))
    }

    fn vip_senders(&self) -> Result<Vec<String>, StorageError> {
        self.worker.run(notifications::vip_senders)
    }

    fn set_vip_senders(&mut self, addresses: &[String]) -> Result<(), StorageError> {
        let addresses = addresses.to_vec();
        self.worker
            .run(move |db| notifications::set_vip_senders(db, &addresses))
    }

    fn sender_logos(&self) -> Result<Vec<SenderLogoRecord>, StorageError> {
        self.worker.run(sender_logos::list)
    }

    fn sender_logo(&self, domain: &str) -> Result<Option<SenderLogoRecord>, StorageError> {
        let domain = domain.to_owned();
        self.worker.run(move |db| sender_logos::get(db, &domain))
    }

    fn put_sender_logo(&mut self, record: &SenderLogoRecord) -> Result<(), StorageError> {
        let record = record.clone();
        self.worker.run(move |db| sender_logos::put(db, &record))
    }

    fn site_icons(&self) -> Result<Vec<SiteIconRecord>, StorageError> {
        self.worker.run(site_icons::list)
    }

    fn site_icon(&self, domain: &str) -> Result<Option<SiteIconRecord>, StorageError> {
        let domain = domain.to_owned();
        self.worker.run(move |db| site_icons::get(db, &domain))
    }

    fn put_site_icon(&mut self, record: &SiteIconRecord) -> Result<(), StorageError> {
        let record = record.clone();
        self.worker.run(move |db| site_icons::put(db, &record))
    }
}
