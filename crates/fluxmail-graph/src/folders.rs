//! Folders: the tree, the roles of the well-known ones, and their changes.
//!
//! The tree comes from `mailFolders/delta`: the first read pages through the
//! whole hierarchy (a hundred folders a request, however deep it nests), and
//! the link Graph ends it with is kept with the tree. Every later read asks
//! only what changed since and applies that to the tree kept. A folder whose
//! counts change is reported again with them, so the counts stay current
//! without a request per folder. A link Graph no longer knows (HTTP 410)
//! starts the tree over.

use std::collections::hash_map::Entry;
use std::collections::{HashMap, VecDeque};

use fluxmail_engine::{RemoteError, RemoteFolder};
use fluxmail_proto::MailboxRole;
use serde_json::json;
use ureq::http::Method;

use crate::batch::Call;
use crate::http::{Http, Reply, protocol, segment, value};
use crate::session::GraphSession;
use crate::wire::{FOLDER_SELECT, Id, Page, WireFolder};

/// Folders per page; Graph's default of 10 would cost a request per ten.
const FOLDER_PAGE: u32 = 100;

/// Graph's well-known folder names and the role each one gives. The mailbox
/// root has none: it is how top-level folders are told from nested ones.
const WELL_KNOWN: [(&str, Option<MailboxRole>); 7] = [
    ("msgfolderroot", None),
    ("inbox", Some(MailboxRole::Inbox)),
    ("drafts", Some(MailboxRole::Drafts)),
    ("sentitems", Some(MailboxRole::Sent)),
    ("deleteditems", Some(MailboxRole::Trash)),
    ("junkemail", Some(MailboxRole::Junk)),
    ("archive", Some(MailboxRole::Archive)),
];

/// The ids behind the well-known names, resolved once per session.
pub(crate) struct WellKnown {
    /// The folder holding every top-level folder.
    root: String,
    roles: HashMap<String, MailboxRole>,
}

impl WellKnown {
    /// Resolves every well-known name in one batch. A folder the mailbox
    /// does not have yet (`archive`) is left out. This is also the first
    /// request of a session, so a refused token shows here, and so does a
    /// shared mailbox the signed-in person may not open.
    pub(crate) fn resolve(http: &Http) -> Result<Self, RemoteError> {
        let calls: Vec<Call> = WELL_KNOWN
            .iter()
            .map(|(name, _)| Call::get(http.under(&format!("/mailFolders/{name}?$select=id"))))
            .collect();
        let mut root = None;
        let mut roles = HashMap::new();
        for ((_, role), answer) in WELL_KNOWN.iter().zip(http.batch(&calls)?) {
            if answer.is_success() {
                let Id { id } = answer.json()?;
                match role {
                    Some(role) => {
                        roles.insert(id, *role);
                    }
                    None => root = Some(id),
                }
            } else if role.is_none() || answer.status != 404 {
                let error = answer.error();
                return Err(match http.shared_mailbox() {
                    Some(address) if matches!(answer.status, 403 | 404) => protocol(format!(
                        "the signed-in person cannot open the mailbox {address} \
                         (it does not exist, or access to it was not given): {}",
                        error.message
                    )),
                    _ => error,
                });
            }
        }
        let root = root.ok_or_else(|| protocol("Graph did not name the mailbox root folder"))?;
        Ok(Self { root, roles })
    }
}

/// The folders as `mailFolders/delta` last reported them, with the link that
/// asks what changed since.
pub(crate) struct FolderTree {
    folders: HashMap<String, WireFolder>,
    /// Graph's delta link without its origin: what the engine's states are.
    state: String,
}

impl GraphSession {
    /// Every visible folder, parents before the folders they hold.
    pub(crate) fn list_folders(&mut self) -> Result<Vec<RemoteFolder>, RemoteError> {
        // Taken out of the session: a read that fails halfway must not leave
        // a half-applied tree behind, so the next read starts over.
        let (mut folders, mut reply) = match self.folder_tree.take() {
            Some(FolderTree { folders, state }) => {
                let reply = self
                    .http
                    .get_url(&self.http.link_of(&state)?, Some(FOLDER_PAGE))?;
                if reply.is_expired_delta() {
                    (HashMap::new(), self.first_folder_page()?)
                } else {
                    (folders, reply.ok()?)
                }
            }
            None => (HashMap::new(), self.first_folder_page()?),
        };
        let state = loop {
            let Page { value, next, delta } = reply.json()?;
            for folder in value {
                apply(&mut folders, folder);
            }
            match (next, delta) {
                (Some(link), _) => {
                    reply = self.http.follow(&link, Some(FOLDER_PAGE))?.ok()?;
                }
                (None, Some(link)) => break self.http.state_of(&link)?,
                (None, None) => {
                    return Err(protocol(
                        "Graph's folder delta answer has neither a next link nor a delta link",
                    ));
                }
            }
        };
        let listed = self.visible(&folders);
        self.folder_tree = Some(FolderTree { folders, state });
        Ok(listed)
    }

    /// The first page of a folder delta, which names every folder.
    fn first_folder_page(&self) -> Result<Reply, RemoteError> {
        self.http
            .get(
                &self.http.under(&format!(
                    "/mailFolders/delta?$select={}",
                    value(FOLDER_SELECT)
                )),
                Some(FOLDER_PAGE),
            )?
            .ok()
    }

    /// The folders reachable from the mailbox root through folders that are
    /// not hidden, level by level. A hidden folder takes everything below it
    /// out of view, as it did when the tree was read a level at a time.
    fn visible(&self, folders: &HashMap<String, WireFolder>) -> Vec<RemoteFolder> {
        let root = self.well_known.root.as_str();
        let mut children: HashMap<&str, Vec<&WireFolder>> = HashMap::new();
        for folder in folders.values() {
            if folder.is_hidden != Some(true)
                && let Some(parent) = folder.parent_folder_id.as_deref()
            {
                children.entry(parent).or_default().push(folder);
            }
        }
        for siblings in children.values_mut() {
            siblings.sort_by(|a, b| (&a.display_name, &a.id).cmp(&(&b.display_name, &b.id)));
        }

        let mut listed = Vec::with_capacity(folders.len());
        let mut parents = VecDeque::from([root]);
        while let Some(parent) = parents.pop_front() {
            for folder in children.get(parent).into_iter().flatten() {
                parents.push_back(folder.id.as_str());
                listed.push(RemoteFolder {
                    id: folder.id.clone(),
                    parent: (parent != root).then(|| parent.to_owned()),
                    name: folder.display_name.clone().unwrap_or_default(),
                    role: self.well_known.roles.get(&folder.id).copied(),
                    total: folder.total_item_count.unwrap_or(0),
                    unread: folder.unread_item_count.unwrap_or(0),
                    subscribed: true,
                    color: None,
                    shared: self.http.shared_mailbox().is_some(),
                    rights: None,
                });
            }
        }
        listed
    }

    /// Creates a folder; returns its id. One of that name that is there
    /// already is the one asked for: the answer to its creation may have
    /// been lost.
    pub(crate) fn create_folder(
        &mut self,
        parent: Option<&str>,
        name: &str,
    ) -> Result<String, RemoteError> {
        let target = match parent {
            Some(parent) => self
                .http
                .under(&format!("/mailFolders/{}/childFolders", segment(parent))),
            None => self.http.under("/mailFolders"),
        };
        let reply = self
            .http
            .send_json(Method::POST, &target, &json!({ "displayName": name }))?;
        if reply.status == 409 {
            // Graph also refuses a name that differs only in case, which is
            // another folder's.
            return self
                .list_folders()?
                .into_iter()
                .find(|folder| folder.name == name && folder.parent.as_deref() == parent)
                .map(|folder| folder.id)
                .ok_or_else(|| reply.error());
        }
        Ok(reply.ok()?.json::<Id>()?.id)
    }

    /// Renames a folder and moves it under `parent` (`None`: the top), each
    /// only when it differs from what the folder has.
    pub(crate) fn rename_folder(
        &self,
        id: &str,
        parent: Option<&str>,
        name: &str,
    ) -> Result<(), RemoteError> {
        let target = self.http.under(&format!("/mailFolders/{}", segment(id)));
        let current: WireFolder = self
            .http
            .get(
                &format!(
                    "{target}?$select={}",
                    value("id,displayName,parentFolderId")
                ),
                None,
            )?
            .ok()?
            .json()?;

        if current.display_name.as_deref() != Some(name) {
            self.http
                .send_json(Method::PATCH, &target, &json!({ "displayName": name }))?
                .ok()?;
        }
        let parent = parent.unwrap_or(&self.well_known.root);
        if current.parent_folder_id.as_deref() != Some(parent) {
            self.http
                .send_json(
                    Method::POST,
                    &format!("{target}/move"),
                    &json!({ "destinationId": parent }),
                )?
                .ok()?;
        }
        Ok(())
    }

    /// Deletes the folder for good; Graph's plain delete would only move it
    /// to Deleted Items. One already gone is no failure.
    pub(crate) fn delete_folder(&self, id: &str) -> Result<(), RemoteError> {
        let target = self
            .http
            .under(&format!("/mailFolders/{}/permanentDelete", segment(id)));
        let reply = self.http.send_empty(Method::POST, &target)?;
        if reply.status != 404 {
            reply.ok()?;
        }
        Ok(())
    }
}

/// Applies one entry of a folder delta to the tree.
fn apply(folders: &mut HashMap<String, WireFolder>, entry: WireFolder) {
    if entry.is_removed() {
        folders.remove(&entry.id);
        return;
    }
    match folders.entry(entry.id.clone()) {
        Entry::Occupied(mut known) => known.get_mut().merge(entry),
        Entry::Vacant(slot) => {
            slot.insert(entry);
        }
    }
}
