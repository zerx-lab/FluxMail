//! The account's mailboxes, kept in step with `Mailbox/changes` (RFC 8620
//! §5.2) instead of fetched whole on every look.
//!
//! The first look is a `Mailbox/get` of everything. Later looks ask what
//! changed since the state it returned, in one request with the gets of the
//! created and updated mailboxes. A server that cannot calculate the
//! changes (`cannotCalculateChanges`) is asked for everything again.

use std::collections::BTreeMap;

use fluxmail_engine::{RemoteError, RemoteFolder};
use fluxmail_proto::MailboxRole;
use serde_json::json;

use crate::api::{Batch, ChangesResult, GetResult};
use crate::client::JmapSession;
use crate::email::{MAILBOX_PROPERTIES, MailboxDoc};

/// The mailboxes as of a state of the server.
#[derive(Debug)]
pub(crate) struct Mailboxes {
    /// The mailbox state the list is as of.
    state: String,
    by_id: BTreeMap<String, Entry>,
}

/// A mailbox and where the server would list it.
#[derive(Debug)]
struct Entry {
    /// `sortOrder` (RFC 8621 §2).
    order: u32,
    folder: RemoteFolder,
}

impl Entry {
    /// The id of `doc` and its entry; `shared` when the account is another
    /// user's.
    fn of(doc: MailboxDoc, shared: bool) -> (String, Self) {
        (
            doc.id.clone(),
            Self {
                order: doc.sort_order,
                folder: doc.into_folder(shared),
            },
        )
    }
}

impl Mailboxes {
    /// The ids of the mailboxes a search of the whole account leaves out:
    /// Trash and Junk.
    fn discarded(&self) -> impl Iterator<Item = String> + '_ {
        self.by_id
            .values()
            .filter(|entry| {
                matches!(
                    entry.folder.role,
                    Some(MailboxRole::Trash | MailboxRole::Junk)
                )
            })
            .map(|entry| entry.folder.id.clone())
    }
}

impl JmapSession {
    /// The ids of the mailboxes a search of the whole account leaves out:
    /// Trash and Junk.
    pub(crate) fn discarded_folders(&mut self) -> Result<Vec<String>, RemoteError> {
        if self.mailboxes.is_none() {
            self.list_folders()?;
        }
        Ok(self
            .mailboxes
            .iter()
            .flat_map(Mailboxes::discarded)
            .collect())
    }

    /// Every mailbox of the account, in the server's order: `sortOrder`,
    /// then name.
    pub(crate) fn list_folders(&mut self) -> Result<Vec<RemoteFolder>, RemoteError> {
        let current = match self.mailboxes.take() {
            Some(known) => match self.catch_up(known)? {
                Some(current) => current,
                None => self.fetch_mailboxes()?,
            },
            None => self.fetch_mailboxes()?,
        };
        let mut entries: Vec<&Entry> = current.by_id.values().collect();
        entries.sort_by(|left, right| {
            (left.order, &left.folder.name, &left.folder.id).cmp(&(
                right.order,
                &right.folder.name,
                &right.folder.id,
            ))
        });
        let folders = entries
            .into_iter()
            .map(|entry| entry.folder.clone())
            .collect();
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
        let shared = !self.session.personal;
        Ok(Mailboxes {
            state: got.state,
            by_id: got
                .list
                .into_iter()
                .map(|doc| Entry::of(doc, shared))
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
            let shared = !self.session.personal;
            for call in [&created, &updated] {
                let got: GetResult<MailboxDoc> = reply.require(call)?;
                for doc in got.list {
                    let (id, entry) = Entry::of(doc, shared);
                    by_id.insert(id, entry);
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
