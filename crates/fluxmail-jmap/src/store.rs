//! [`StoreSession`] for a JMAP connection: every method forwards to the
//! inherent method of the same name in `read.rs`, `write.rs` or `push.rs`.

use std::sync::Arc;
use std::time::Duration;

use fluxmail_engine::{
    BackfillPage, Delta, Envelope, IdleOutcome, Interrupt, Lookup, RemoteEdit, RemoteError,
    RemoteFolder, RemoteItem, RemoteReceipt, SearchHits, ServerIdentity, ServerRule, SieveSession,
    StoreFeatures, StoreSession, SubmissionStatus,
};
use fluxmail_proto::{
    AclEntry, AclRights, Identity, IdentityFields, MailboxRole, MessageBody, MessageFlags,
    MessageId, Quota, SearchCriteria, SharingPrincipal, Vacation,
};

use crate::client::JmapSession;
use crate::state::{Backfill, DeltaState};

impl StoreSession for JmapSession {
    fn archive_total(&mut self, folder: &str) -> Result<Option<u32>, RemoteError> {
        self.count_with_files(folder).map(Some)
    }

    fn archive_page(
        &mut self,
        folder: &str,
        until: Option<i64>,
        skip: u32,
        count: u32,
    ) -> Result<fluxmail_engine::ArchivePage, RemoteError> {
        self.files_page(folder, until, skip, count)
    }
    fn features(&self) -> StoreFeatures {
        StoreFeatures {
            push: self.session.event_source_url.is_some() || self.session.web_socket_push.is_some(),
            subscriptions: true,
            quota: self.session.quota,
            max_upload: self.session.limits.max_upload,
            receipts: self.session.mdn,
            rules: self.session.sieve.is_some(),
            vacation: self.session.vacation,
            deferred_send: self.session.future_release.is_some(),
            hold_limit: self.session.future_release,
            part_ranges: true,
            sharing: self.session.principals_account.is_some(),
        }
    }

    fn opened_account(&self) -> Option<&str> {
        Some(&self.session.account_id)
    }

    fn folders(&mut self) -> Result<Vec<RemoteFolder>, RemoteError> {
        self.list_folders()
    }

    fn changes(
        &mut self,
        folder: &str,
        state: Option<&str>,
        limit: u32,
    ) -> Result<Delta, RemoteError> {
        self.changes(folder, state, limit)
    }

    fn checkpoint_has_older(&self, state: Option<&str>) -> Option<bool> {
        state
            .and_then(DeltaState::decode)
            .and_then(|state| state.backfill)
            .map(|boundary| !matches!(boundary, Backfill::End))
    }

    fn older(
        &mut self,
        folder: &str,
        oldest: &str,
        count: u32,
    ) -> Result<BackfillPage, RemoteError> {
        self.older(folder, oldest, count)
    }

    fn items(&mut self, folder: &str, ids: &[&str]) -> Result<Vec<Lookup>, RemoteError> {
        self.items(folder, ids)
    }

    fn thread(&mut self, id: &str) -> Result<Vec<RemoteItem>, RemoteError> {
        self.thread(id)
    }

    fn fetch_raw(&mut self, id: &str) -> Result<Option<Vec<u8>>, RemoteError> {
        self.fetch_raw(id)
    }

    fn fetch_body(
        &mut self,
        id: &str,
        message: MessageId,
    ) -> Result<Option<MessageBody>, RemoteError> {
        self.fetch_body(id, message)
    }

    /// A JMAP part id is a blob id; the blob needs no message to name it.
    fn fetch_part(&mut self, _id: &str, part: &str) -> Result<Option<Vec<u8>>, RemoteError> {
        self.download_part(part)
    }

    /// A range of a part: the server cuts it when it honors `Range`; one
    /// that does not sends the whole blob, which is cut here.
    fn fetch_part_range(
        &mut self,
        _id: &str,
        part: &str,
        offset: u64,
        length: u64,
    ) -> Result<Option<Vec<u8>>, RemoteError> {
        self.download_part_range(part, offset, length)
    }

    fn set_flags(&mut self, changes: &[RemoteEdit]) -> Result<(), RemoteError> {
        self.set_flags(changes)
    }

    fn unread_ids(&mut self, folder: &str, before: i64) -> Result<Vec<String>, RemoteError> {
        self.unread_ids(folder, before)
    }

    fn list_ids(
        &mut self,
        folder: &str,
        criteria: &SearchCriteria,
        _page: Option<&str>,
    ) -> Result<(Vec<String>, Option<String>), RemoteError> {
        self.matching_ids(folder, criteria).map(|ids| (ids, None))
    }

    fn mark_read(&mut self, ids: &[String]) -> Result<(), RemoteError> {
        self.mark_read(ids)
    }

    fn move_items(
        &mut self,
        ids: &[String],
        from: &str,
        to: &str,
    ) -> Result<Vec<(String, String)>, RemoteError> {
        self.move_items(ids, from, to)
    }

    fn copy_items(
        &mut self,
        ids: &[String],
        to: &str,
    ) -> Result<Vec<(String, String)>, RemoteError> {
        self.copy_items(ids, to)
    }

    fn destroy(&mut self, ids: &[String], folder: &str) -> Result<Vec<String>, RemoteError> {
        self.destroy_in(ids, folder)
    }

    fn create_folder(
        &mut self,
        parent: Option<&str>,
        name: &str,
        role: Option<MailboxRole>,
    ) -> Result<String, RemoteError> {
        self.create_folder(parent, name, role)
    }

    fn rename_folder(
        &mut self,
        id: &str,
        parent: Option<&str>,
        name: &str,
    ) -> Result<(), RemoteError> {
        self.rename_folder(id, parent, name)
    }

    fn delete_folder(&mut self, id: &str) -> Result<(), RemoteError> {
        self.delete_folder(id)
    }

    fn set_subscribed(&mut self, id: &str, subscribed: bool) -> Result<(), RemoteError> {
        self.set_subscribed(id, subscribed)
    }

    fn append(
        &mut self,
        folder: &str,
        raw: &[u8],
        flags: MessageFlags,
        received: Option<i64>,
    ) -> Result<String, RemoteError> {
        self.append(folder, raw, flags, received)
    }

    fn append_replacing(
        &mut self,
        folder: &str,
        raw: &[u8],
        flags: MessageFlags,
        received: Option<i64>,
        replaces: &str,
    ) -> Result<(String, bool), RemoteError> {
        self.append_replacing(folder, raw, flags, received, replaces)
    }

    fn submit(
        &mut self,
        raw: &[u8],
        envelope: &Envelope,
        sent_folder: Option<&str>,
    ) -> Result<(), RemoteError> {
        self.submit(raw, envelope, sent_folder)
    }

    fn submit_unfiled(
        &mut self,
        raw: &[u8],
        envelope: &Envelope,
        staging: &str,
    ) -> Result<(), RemoteError> {
        self.submit_unfiled(raw, envelope, staging)
    }

    fn submit_replacing(
        &mut self,
        raw: &[u8],
        envelope: &Envelope,
        sent_folder: Option<&str>,
        replaces: &str,
    ) -> Result<bool, RemoteError> {
        self.submit_replacing(raw, envelope, sent_folder, replaces)
    }

    fn max_delayed_send(&self) -> u32 {
        self.session.max_delayed_send
    }

    fn submit_delayed(
        &mut self,
        raw: &[u8],
        envelope: &Envelope,
        sent_folder: Option<&str>,
        seconds: u32,
    ) -> Result<(String, SubmissionStatus), RemoteError> {
        self.submit_delayed(raw, envelope, sent_folder, seconds)
    }

    fn find_submissions(&mut self, message_id: &str) -> Result<Vec<String>, RemoteError> {
        self.find_submissions(message_id)
    }

    fn submission_status(&mut self, id: &str) -> Result<SubmissionStatus, RemoteError> {
        self.submission_status(id)
    }

    fn cancel_submission(&mut self, id: &str) -> Result<(), RemoteError> {
        self.cancel_submission(id)
    }

    fn search(
        &mut self,
        folder: Option<&str>,
        criteria: &SearchCriteria,
        limit: u32,
    ) -> Result<Vec<RemoteItem>, RemoteError> {
        self.search(folder, criteria, limit)
    }

    fn search_hits(
        &mut self,
        folder: Option<&str>,
        criteria: &SearchCriteria,
        limit: u32,
    ) -> Result<SearchHits, RemoteError> {
        self.search_hits_while(folder, criteria, limit, &|| true)
    }

    fn search_hits_while(
        &mut self,
        folder: Option<&str>,
        criteria: &SearchCriteria,
        limit: u32,
        waiting: &dyn Fn() -> bool,
    ) -> Result<SearchHits, RemoteError> {
        JmapSession::search_hits(self, folder, criteria, limit, waiting)
    }

    fn send_receipt(&mut self, receipt: &RemoteReceipt<'_>) -> Result<(), RemoteError> {
        JmapSession::send_receipt(self, receipt)
    }

    fn server_identities(&mut self) -> Result<Vec<ServerIdentity>, RemoteError> {
        JmapSession::server_identities(self)
    }

    fn update_identity(&mut self, identity: &Identity) -> Result<(), RemoteError> {
        JmapSession::update_identity(self, identity)
    }

    fn create_identity(&mut self, identity: &IdentityFields) -> Result<String, RemoteError> {
        JmapSession::create_identity(self, identity)
    }

    fn destroy_identity(&mut self, remote_id: &str) -> Result<(), RemoteError> {
        JmapSession::destroy_identity(self, remote_id)
    }

    fn principals(&mut self) -> Result<Vec<SharingPrincipal>, RemoteError> {
        JmapSession::principals(self)
    }

    fn folder_acl(&mut self, folder: &str) -> Result<Vec<AclEntry>, RemoteError> {
        JmapSession::folder_acl(self, folder)
    }

    fn folder_acl_rights(
        &mut self,
        folder: &str,
        identifier: &str,
    ) -> Result<AclRights, RemoteError> {
        JmapSession::folder_acl_rights(self, folder, identifier)
    }

    fn set_folder_acl(
        &mut self,
        folder: &str,
        identifier: &str,
        rights: &str,
    ) -> Result<(), RemoteError> {
        JmapSession::set_folder_acl(self, folder, identifier, rights)
    }

    fn delete_folder_acl(&mut self, folder: &str, identifier: &str) -> Result<(), RemoteError> {
        JmapSession::delete_folder_acl(self, folder, identifier)
    }

    fn quota(&mut self) -> Result<Vec<Quota>, RemoteError> {
        self.quotas()
    }

    fn rules(&mut self) -> Result<Vec<ServerRule>, RemoteError> {
        JmapSession::rules(self)
    }

    fn set_rules(&mut self, rules: &[ServerRule]) -> Result<Vec<ServerRule>, RemoteError> {
        JmapSession::set_rules(self, rules)
    }

    fn vacation(&mut self) -> Result<Vacation, RemoteError> {
        JmapSession::vacation(self)
    }

    fn set_vacation(&mut self, vacation: &Vacation) -> Result<(), RemoteError> {
        JmapSession::set_vacation(self, vacation)
    }

    fn sieve(self: Box<Self>) -> Result<Box<dyn SieveSession>, RemoteError> {
        let scripts = (*self).scripts()?;
        Ok(Box::new(scripts))
    }

    fn wait(&mut self, timeout: Duration) -> Result<IdleOutcome, RemoteError> {
        self.wait_push(timeout)
    }

    fn interrupter(&self) -> Option<Arc<dyn Interrupt>> {
        Some(self.http.interrupter())
    }

    fn close(&mut self) {
        self.push = None;
        self.http.shutdown();
    }
}
