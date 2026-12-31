//! A signed-in Graph connection as the engine's [`StoreSession`].

use std::sync::Arc;
use std::time::Duration;

use fluxmail_engine::{
    BackfillPage, Delta, Envelope, IdleOutcome, Interrupt, Lookup, RemoteEdit, RemoteError,
    RemoteFolder, RemoteItem, SearchHits, ServerIdentity, ServerRule, StoreFeatures, StoreSession,
    SubmissionStatus,
};
use fluxmail_proto::{
    KeywordColor, KeywordHue, MessageBody, MessageFlags, MessageId, Quota, SearchCriteria, Vacation,
};

use crate::folders::{FolderTree, WellKnown};
use crate::http::{Http, unsupported};
use crate::leftover::Leftover;
use crate::outbox::MAX_DELAYED_SEND;
use crate::{categories, identities, rules, vacation};

/// The largest message Exchange Online takes, in bytes (150 MB).
const MAX_MESSAGE: u64 = 150 * 1024 * 1024;

/// One session: a bearer token and what the mailbox's well-known folders
/// are called. Everything it does is a request or a batch to Graph.
pub(crate) struct GraphSession {
    pub(crate) http: Http,
    pub(crate) well_known: WellKnown,
    /// The folders as the last `mailFolders/delta` round left them; `None`
    /// before the first round.
    pub(crate) folder_tree: Option<FolderTree>,
    /// What the last lookup found of an interrupted import, for the import
    /// that follows it.
    pub(crate) leftover: Option<Leftover>,
}

impl GraphSession {
    /// Signs in with `token`: resolving the well-known folders is the first
    /// request, so a refused token fails here.
    pub(crate) fn open(http: Http) -> Result<Self, RemoteError> {
        let well_known = WellKnown::resolve(&http)?;
        Ok(Self {
            http,
            well_known,
            folder_tree: None,
            leftover: None,
        })
    }
}

impl StoreSession for GraphSession {
    fn archive_total(&mut self, folder: &str) -> Result<Option<u32>, RemoteError> {
        self.count_with_files(folder)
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
        // No push (change notifications need a public endpoint), no
        // subscriptions, no quota resource. A draft carries a deferred send
        // time, which Graph honors. Exchange Online takes a message of 150 MB
        // at most.
        StoreFeatures {
            max_upload: Some(MAX_MESSAGE),
            deferred_send: true,
            rules: true,
            vacation: true,
            ..StoreFeatures::default()
        }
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
        GraphSession::changes(self, folder, state, limit)
    }

    fn checkpoint_has_older(&self, state: Option<&str>) -> Option<bool> {
        state.and_then(crate::sync::checkpoint_has_older)
    }

    fn reports_whole_folder(&self, state: &str) -> bool {
        crate::sync::reports_whole_folder(state)
    }

    fn older(
        &mut self,
        folder: &str,
        oldest: &str,
        count: u32,
    ) -> Result<BackfillPage, RemoteError> {
        GraphSession::older(self, folder, oldest, count)
    }

    fn items(&mut self, folder: &str, ids: &[&str]) -> Result<Vec<Lookup>, RemoteError> {
        GraphSession::items(self, folder, ids)
    }

    fn find_message(
        &mut self,
        folder: &str,
        message_id: &str,
        received: i64,
    ) -> Result<Option<String>, RemoteError> {
        GraphSession::find_message(self, folder, message_id, received)
    }

    fn import(
        &mut self,
        folder: &str,
        raw: &[u8],
        flags: MessageFlags,
        received: i64,
        created: &mut dyn FnMut(&str),
    ) -> Result<String, RemoteError> {
        GraphSession::import(self, folder, raw, flags, received, created)
    }

    fn finish_import(
        &mut self,
        folder: &str,
        id: &str,
        raw: &[u8],
        flags: MessageFlags,
        received: i64,
    ) -> Result<bool, RemoteError> {
        GraphSession::finish_import(self, folder, id, raw, flags, received)
    }

    fn thread(&mut self, id: &str) -> Result<Vec<RemoteItem>, RemoteError> {
        GraphSession::thread(self, id)
    }

    fn fetch_raw(&mut self, id: &str) -> Result<Option<Vec<u8>>, RemoteError> {
        GraphSession::fetch_raw(self, id)
    }

    fn fetch_body(
        &mut self,
        id: &str,
        message: MessageId,
    ) -> Result<Option<MessageBody>, RemoteError> {
        GraphSession::fetch_body(self, id, message)
    }

    fn fetch_part(&mut self, id: &str, part: &str) -> Result<Option<Vec<u8>>, RemoteError> {
        GraphSession::fetch_part(self, id, part)
    }

    fn set_flags(&mut self, changes: &[RemoteEdit]) -> Result<(), RemoteError> {
        GraphSession::set_flags(self, changes)
    }

    fn unread_ids(&mut self, folder: &str, before: i64) -> Result<Vec<String>, RemoteError> {
        GraphSession::unread_ids(self, folder, before)
    }

    fn list_ids(
        &mut self,
        folder: &str,
        criteria: &SearchCriteria,
        page: Option<&str>,
    ) -> Result<(Vec<String>, Option<String>), RemoteError> {
        GraphSession::list_ids(self, folder, criteria, page)
    }

    fn mark_read(&mut self, ids: &[String]) -> Result<(), RemoteError> {
        GraphSession::mark_read(self, ids)
    }

    /// Graph moves a message out of whichever folder holds it, so `from`
    /// goes unused.
    fn move_items(
        &mut self,
        ids: &[String],
        _from: &str,
        to: &str,
    ) -> Result<Vec<(String, String)>, RemoteError> {
        self.relocate(ids, to, "move")
    }

    fn copy_items(
        &mut self,
        ids: &[String],
        to: &str,
    ) -> Result<Vec<(String, String)>, RemoteError> {
        self.relocate(ids, to, "copy")
    }

    fn destroy(&mut self, ids: &[String], folder: &str) -> Result<Vec<String>, RemoteError> {
        self.destroy_in(ids, folder)
    }

    fn create_folder(
        &mut self,
        parent: Option<&str>,
        name: &str,
        _role: Option<fluxmail_proto::MailboxRole>,
    ) -> Result<String, RemoteError> {
        GraphSession::create_folder(self, parent, name)
    }

    fn rename_folder(
        &mut self,
        id: &str,
        parent: Option<&str>,
        name: &str,
    ) -> Result<(), RemoteError> {
        GraphSession::rename_folder(self, id, parent, name)
    }

    fn delete_folder(&mut self, id: &str) -> Result<(), RemoteError> {
        GraphSession::delete_folder(self, id)
    }

    fn set_subscribed(&mut self, _id: &str, _subscribed: bool) -> Result<(), RemoteError> {
        Err(unsupported("folder subscriptions are not offered by Graph"))
    }

    fn append(
        &mut self,
        folder: &str,
        raw: &[u8],
        flags: MessageFlags,
        received: Option<i64>,
    ) -> Result<String, RemoteError> {
        GraphSession::append(self, folder, raw, flags, received)
    }

    fn append_replacing(
        &mut self,
        folder: &str,
        raw: &[u8],
        flags: MessageFlags,
        received: Option<i64>,
        replaces: &str,
    ) -> Result<(String, bool), RemoteError> {
        GraphSession::append_replacing(self, folder, raw, flags, received, replaces)
    }

    /// Graph keeps the sent copy in Sent Items, so `sent_folder` goes unused.
    fn submit(
        &mut self,
        raw: &[u8],
        envelope: &Envelope,
        _sent_folder: Option<&str>,
    ) -> Result<(), RemoteError> {
        GraphSession::submit(self, raw, envelope)
    }

    fn submit_replacing(
        &mut self,
        raw: &[u8],
        envelope: &Envelope,
        _sent_folder: Option<&str>,
        replaces: &str,
    ) -> Result<bool, RemoteError> {
        GraphSession::submit_replacing(self, raw, envelope, replaces)
    }

    /// Graph keeps the sent copy in Sent Items, so `sent_folder` goes
    /// unused. The moment to send at is `envelope.hold_until`: Graph counts
    /// in clock time, not in a wait.
    fn submit_delayed(
        &mut self,
        raw: &[u8],
        envelope: &Envelope,
        _sent_folder: Option<&str>,
        _seconds: u32,
    ) -> Result<(String, SubmissionStatus), RemoteError> {
        GraphSession::submit_delayed(self, raw, envelope).map(|id| (id, SubmissionStatus::Pending))
    }

    fn max_delayed_send(&self) -> u32 {
        MAX_DELAYED_SEND
    }

    /// A held message is named by its `Message-ID`, in angle brackets,
    /// whether or not Graph has it: its status tells.
    fn find_submissions(&mut self, message_id: &str) -> Result<Vec<String>, RemoteError> {
        Ok(vec![format!("<{message_id}>")])
    }

    fn submission_status(&mut self, id: &str) -> Result<SubmissionStatus, RemoteError> {
        GraphSession::submission_status(self, id)
    }

    fn cancel_submission(&mut self, id: &str) -> Result<(), RemoteError> {
        GraphSession::cancel_submission(self, id)
    }

    fn server_identities(&mut self) -> Result<Vec<ServerIdentity>, RemoteError> {
        identities::server_identities(&self.http)
    }

    fn set_focused(&mut self, ids: &[String], focused: bool) -> Result<(), RemoteError> {
        GraphSession::set_focused(self, ids, focused)
    }

    fn keyword_colors(&mut self) -> Result<Vec<KeywordColor>, RemoteError> {
        categories::keyword_colors(&self.http)
    }

    fn set_keyword_color(&mut self, keyword: &str, color: KeywordHue) -> Result<(), RemoteError> {
        categories::set_keyword_color(&self.http, keyword, color)
    }

    fn search(
        &mut self,
        folder: Option<&str>,
        criteria: &SearchCriteria,
        limit: u32,
    ) -> Result<Vec<RemoteItem>, RemoteError> {
        GraphSession::search(self, folder, criteria, limit)
    }

    fn search_hits_while(
        &mut self,
        folder: Option<&str>,
        criteria: &SearchCriteria,
        limit: u32,
        waiting: &dyn Fn() -> bool,
    ) -> Result<SearchHits, RemoteError> {
        Ok(SearchHits {
            items: self.search_while(folder, criteria, limit, waiting)?,
            snippets: Vec::new(),
        })
    }

    fn rules(&mut self) -> Result<Vec<ServerRule>, RemoteError> {
        rules::rules(&self.http)
    }

    fn set_rules(&mut self, rules: &[ServerRule]) -> Result<Vec<ServerRule>, RemoteError> {
        rules::set_rules(&self.http, rules)
    }

    fn vacation(&mut self) -> Result<Vacation, RemoteError> {
        vacation::vacation(&self.http)
    }

    fn set_vacation(&mut self, vacation: &Vacation) -> Result<(), RemoteError> {
        vacation::set_vacation(&self.http, vacation)
    }

    fn quota(&mut self) -> Result<Vec<Quota>, RemoteError> {
        Err(unsupported("Graph has no mail quota to report"))
    }

    fn wait(&mut self, _timeout: Duration) -> Result<IdleOutcome, RemoteError> {
        Err(unsupported("Graph offers no push to wait on"))
    }

    fn interrupter(&self) -> Option<Arc<dyn Interrupt>> {
        Some(self.http.interrupter())
    }

    fn close(&mut self) {
        self.http.close();
    }
}
