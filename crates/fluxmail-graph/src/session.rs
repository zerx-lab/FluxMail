//! A signed-in Graph connection as the engine's [`StoreSession`].

use std::sync::Arc;
use std::time::Duration;

use fluxmail_engine::{
    BackfillPage, Delta, Envelope, IdleOutcome, Interrupt, RemoteError, RemoteFolder, RemoteItem,
    ServerRule, StoreFeatures, StoreSession,
};
use fluxmail_proto::{MessageFlags, Quota, SearchCriteria, Vacation};

use crate::folders::{FolderTree, WellKnown};
use crate::http::{Http, unsupported};
use crate::{rules, vacation};

/// One session: a bearer token and what the mailbox's well-known folders
/// are called. Everything it does is a request or a batch to Graph.
pub(crate) struct GraphSession {
    pub(crate) http: Http,
    pub(crate) well_known: WellKnown,
    /// The folders as the last `mailFolders/delta` round left them; `None`
    /// before the first round.
    pub(crate) folder_tree: Option<FolderTree>,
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
        })
    }
}

impl StoreSession for GraphSession {
    fn features(&self) -> StoreFeatures {
        // No push (change notifications need a public endpoint), no
        // subscriptions, no quota resource, and no stated size limit. A draft
        // carries a deferred send time, which Graph honors.
        StoreFeatures {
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

    fn older(
        &mut self,
        folder: &str,
        oldest: &str,
        count: u32,
    ) -> Result<BackfillPage, RemoteError> {
        Ok(BackfillPage {
            items: GraphSession::older(self, folder, oldest, count)?,
            state: None,
        })
    }

    fn thread(&mut self, id: &str) -> Result<Vec<RemoteItem>, RemoteError> {
        GraphSession::thread(self, id)
    }

    fn fetch_raw(&mut self, id: &str) -> Result<Option<Vec<u8>>, RemoteError> {
        GraphSession::fetch_raw(self, id)
    }

    fn fetch_part(&mut self, id: &str, part: &str) -> Result<Option<Vec<u8>>, RemoteError> {
        GraphSession::fetch_part(self, id, part)
    }

    fn set_flags(
        &mut self,
        changes: &[(String, MessageFlags, Vec<String>)],
    ) -> Result<(), RemoteError> {
        GraphSession::set_flags(self, changes)
    }

    fn unread_ids(&mut self, folder: &str, before: i64) -> Result<Vec<String>, RemoteError> {
        GraphSession::unread_ids(self, folder, before)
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

    fn destroy(&mut self, ids: &[String]) -> Result<(), RemoteError> {
        GraphSession::destroy(self, ids)
    }

    fn create_folder(&mut self, parent: Option<&str>, name: &str) -> Result<String, RemoteError> {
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

    fn search(
        &mut self,
        folder: Option<&str>,
        criteria: &SearchCriteria,
        limit: u32,
    ) -> Result<Vec<RemoteItem>, RemoteError> {
        GraphSession::search(self, folder, criteria, limit)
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
