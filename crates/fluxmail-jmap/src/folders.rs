//! The account's mailboxes, kept in step with `Mailbox/changes` (RFC 8620
//! §5.2) instead of fetched whole on every look.
//!
//! The first look is a `Mailbox/get` of everything. Later looks ask what
//! changed since the state it returned, in one request with the gets of the
//! created and updated mailboxes. A server that cannot calculate the
//! changes (`cannotCalculateChanges`) is asked for everything again.

use std::collections::BTreeMap;

use fluxmail_engine::{RemoteError, RemoteFolder};
use serde_json::json;

use crate::api::{Batch, ChangesResult, GetResult};
use crate::client::JmapSession;
use crate::email::{MAILBOX_PROPERTIES, MailboxDoc};

/// The mailboxes as of a state of the server.
#[derive(Debug)]
pub(crate) struct Mailboxes {
    /// The mailbox state the list is as of.
    state: String,
    by_id: BTreeMap<String, RemoteFolder>,
}

impl JmapSession {
    /// Every mailbox of the account.
    pub(crate) fn list_folders(&mut self) -> Result<Vec<RemoteFolder>, RemoteError> {
        let current = match self.mailboxes.take() {
            Some(known) => match self.catch_up(known)? {
                Some(current) => current,
                None => self.fetch_mailboxes()?,
            },
            None => self.fetch_mailboxes()?,
        };
        let folders = current.by_id.values().cloned().collect();
        self.mailboxes = Some(current);
        Ok(folders)
    }

    /// Every mailbox, from the server.
    fn fetch_mailboxes(&mut self) -> Result<Mailboxes, RemoteError> {
        let account = self.account();
        let mut batch = Batch::new();
        let get = batch.call(
            "Mailbox/get",
            &account,
            json!({ "ids": null, "properties": MAILBOX_PROPERTIES }),
        );
        let reply = self.run(&batch)?;
        let got: GetResult<MailboxDoc> = reply.require(&get)?;
        Ok(Mailboxes {
            state: got.state,
            by_id: got
                .list
                .into_iter()
                .map(|doc| (doc.id.clone(), doc.into_folder()))
                .collect(),
        })
    }

    /// `known` brought up to date with what changed since its state; `None`
    /// when the server cannot say what changed.
    fn catch_up(&mut self, known: Mailboxes) -> Result<Option<Mailboxes>, RemoteError> {
        let account = self.account();
        // Bounds each answer by what one `/get` may carry.
        let max = self.chunk();
        let Mailboxes {
            mut state,
            mut by_id,
        } = known;
        loop {
            let mut batch = Batch::new();
            let changes = batch.call(
                "Mailbox/changes",
                &account,
                json!({ "sinceState": state, "maxChanges": max }),
            );
            let created = batch.call(
                "Mailbox/get",
                &account,
                json!({
                    "#ids": changes.reference("/created"),
                    "properties": MAILBOX_PROPERTIES,
                }),
            );
            let updated = batch.call(
                "Mailbox/get",
                &account,
                json!({
                    "#ids": changes.reference("/updated"),
                    "properties": MAILBOX_PROPERTIES,
                }),
            );
            let reply = self.run(&batch)?;
            let changed: ChangesResult = match reply.get(&changes) {
                Ok(changed) => changed,
                Err(error) if error.is("cannotCalculateChanges") => return Ok(None),
                Err(error) => return Err(error.into_remote("Mailbox/changes")),
            };
            for call in [&created, &updated] {
                let got: GetResult<MailboxDoc> = reply.require(call)?;
                for doc in got.list {
                    by_id.insert(doc.id.clone(), doc.into_folder());
                }
            }
            for id in &changed.destroyed {
                by_id.remove(id);
            }
            state = changed.new_state;
            if !changed.has_more_changes {
                return Ok(Some(Mailboxes { state, by_id }));
            }
        }
    }
}
