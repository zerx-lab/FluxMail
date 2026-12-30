//! The account's mailboxes, kept in step with `Mailbox/changes` (RFC 8620
//! §5.2) instead of fetched whole on every look.
//!
//! The first look is a `Mailbox/get` of everything. Later looks ask what
//! changed since the state it returned, in one request with the gets of the
//! created and updated mailboxes. A server that cannot calculate the
//! changes (`cannotCalculateChanges`) is asked for everything again.
//!
//! A server with more mailboxes than one `/get` carries refuses that first
//! get or answers part of it; the mailboxes are then listed by id
//! (`Mailbox/query`) and read in pieces.

use std::collections::BTreeMap;

use fluxmail_engine::{RemoteError, RemoteErrorKind, RemoteFolder};
use fluxmail_proto::MailboxRole;
use serde_json::{Value, json};

use crate::api::{Batch, CallId, ChangesResult, GetResult, Reply, strings};
use crate::client::JmapSession;
use crate::email::{MAILBOX_PROPERTIES, MailboxDoc};
use crate::read::QUERY_PAGE;

/// How many times a listing by pages starts over when the mailboxes moved
/// between two of them.
const LISTING_ATTEMPTS: usize = 4;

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
        let (state, list) = self.every_mailbox(&reply, &get, &MAILBOX_PROPERTIES)?;
        let shared = !self.session.personal;
        Ok(Mailboxes {
            state,
            by_id: list.into_iter().map(|doc| Entry::of(doc, shared)).collect(),
        })
    }

    /// The mailbox state and every mailbox, `call` being a `Mailbox/get` of
    /// all of them. Past its `maxObjectsInGet` a server refuses that
    /// (`requestTooLarge`) or, as Stalwart does, answers the first so many:
    /// a list of just that length is not trusted to be whole.
    pub(crate) fn every_mailbox(
        &mut self,
        reply: &Reply,
        call: &CallId,
        properties: &[&str],
    ) -> Result<(String, Vec<MailboxDoc>), RemoteError> {
        let account = self.account();
        // The state is the one from before the mailboxes are listed: what
        // changes meanwhile is reported again.
        let state = match reply.get::<GetResult<MailboxDoc>>(call) {
            Ok(got) if got.list.len() != self.session.limits.server_max_get => {
                return Ok((got.state, got.list));
            }
            Ok(got) => got.state,
            Err(error) if error.is("requestTooLarge") => {
                let mut batch = Batch::new();
                let none = batch.call(
                    "Mailbox/get",
                    &account,
                    json!({ "ids": [], "properties": ["id"] }),
                );
                let got: GetResult<MailboxDoc> = self.run(&batch)?.require(&none)?;
                got.state
            }
            Err(error) => return Err(error.into_remote(call.method())),
        };
        let ids = self.mailbox_ids(&account)?;
        let mut list = Vec::with_capacity(ids.len());
        for part in ids.chunks(self.chunk()) {
            let mut batch = Batch::new();
            let get = batch.call(
                "Mailbox/get",
                &account,
                json!({ "ids": strings(part), "properties": properties }),
            );
            let got: GetResult<MailboxDoc> = self.run(&batch)?.require(&get)?;
            list.extend(got.list);
        }
        Ok((state, list))
    }

    /// The ids of every mailbox. Each page starts with the last id of the
    /// one before: when it does not, the mailboxes moved in between, and the
    /// listing starts over, as one that moved up a position would be left
    /// out, and what is stored of it deleted. The query state does not tell:
    /// servers move it with the mail counts too.
    fn mailbox_ids(&mut self, account: &str) -> Result<Vec<String>, RemoteError> {
        'listing: for _ in 0..LISTING_ATTEMPTS {
            let mut ids: Vec<String> = Vec::new();
            loop {
                let start = ids.len().saturating_sub(1);
                let page =
                    self.query_page("Mailbox/query", account, &Value::Null, &Value::Null, start)?;
                // Apache James knows no pages: it answers all of them, from
                // the first on, whatever the position.
                if start > 0 && page.position == Some(0) && !page.ids.is_empty() {
                    return Ok(page.ids);
                }
                let last = page.is_last(QUERY_PAGE);
                match ids.last() {
                    None => ids = page.ids,
                    Some(held) => {
                        let moved = page.ids.first() != Some(held);
                        let stuck = page.ids.len() == 1 && !last;
                        if moved || stuck {
                            continue 'listing;
                        }
                        ids.extend(page.ids.into_iter().skip(1));
                    }
                }
                if last {
                    return Ok(ids);
                }
            }
        }
        // The stored mailboxes sync all the same.
        Err(RemoteError::new(
            RemoteErrorKind::Deferred,
            "the mailboxes kept changing while they were listed",
        ))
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
