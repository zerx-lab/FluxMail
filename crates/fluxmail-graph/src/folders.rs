//! Folders: the tree, the roles of the well-known ones, and their changes.

use std::collections::{HashMap, HashSet};

use fluxmail_engine::{RemoteError, RemoteFolder};
use fluxmail_proto::MailboxRole;
use serde_json::json;
use ureq::http::Method;

use crate::batch::Call;
use crate::http::{Http, protocol, segment, value};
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
    /// request of a session, so a refused token shows here.
    pub(crate) fn resolve(http: &Http) -> Result<Self, RemoteError> {
        let calls: Vec<Call> = WELL_KNOWN
            .iter()
            .map(|(name, _)| Call::get(format!("/me/mailFolders/{name}?$select=id")))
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
                return Err(answer.error());
            }
        }
        let root = root.ok_or_else(|| protocol("Graph did not name the mailbox root folder"))?;
        Ok(Self { root, roles })
    }
}

impl GraphSession {
    /// Every visible folder: the top level, then each level of children, a
    /// batch per level.
    pub(crate) fn list_folders(&self) -> Result<Vec<RemoteFolder>, RemoteError> {
        let options = format!("$select={}&$top={FOLDER_PAGE}", value(FOLDER_SELECT));
        let mut folders = Vec::new();
        let mut seen = HashSet::new();

        let top = self
            .http
            .get(&format!("/me/mailFolders?{options}"), None)?
            .ok()?;
        self.collect_folders(top.json()?, &mut folders, &mut seen)?;

        let mut level_start = 0;
        loop {
            let parents: Vec<String> = folders
                .iter()
                .skip(level_start)
                .filter(|folder| folder.child_folder_count.unwrap_or(0) > 0)
                .map(|folder| folder.id.clone())
                .collect();
            level_start = folders.len();
            if parents.is_empty() {
                break;
            }
            let calls: Vec<Call> = parents
                .iter()
                .map(|id| {
                    Call::get(format!(
                        "/me/mailFolders/{}/childFolders?{options}",
                        segment(id)
                    ))
                })
                .collect();
            for answer in self.http.batch(&calls)? {
                self.collect_folders(answer.ok()?.json()?, &mut folders, &mut seen)?;
            }
        }

        let roots = &self.well_known;
        Ok(folders
            .into_iter()
            .map(|folder| RemoteFolder {
                parent: folder
                    .parent_folder_id
                    .filter(|parent| *parent != roots.root),
                name: folder.display_name.unwrap_or_default(),
                role: roots.roles.get(&folder.id).copied(),
                total: folder.total_item_count.unwrap_or(0),
                unread: folder.unread_item_count.unwrap_or(0),
                subscribed: true,
                id: folder.id,
            })
            .collect())
    }

    /// Adds the visible folders of `page` and of the pages after it.
    fn collect_folders(
        &self,
        mut page: Page<WireFolder>,
        folders: &mut Vec<WireFolder>,
        seen: &mut HashSet<String>,
    ) -> Result<(), RemoteError> {
        loop {
            let Page { value, next, .. } = page;
            for folder in value {
                if folder.is_hidden != Some(true) && seen.insert(folder.id.clone()) {
                    folders.push(folder);
                }
            }
            match next {
                Some(link) => page = self.http.follow(&link, None)?.ok()?.json()?,
                None => return Ok(()),
            }
        }
    }

    pub(crate) fn create_folder(
        &self,
        parent: Option<&str>,
        name: &str,
    ) -> Result<String, RemoteError> {
        let target = match parent {
            Some(parent) => format!("/me/mailFolders/{}/childFolders", segment(parent)),
            None => "/me/mailFolders".to_owned(),
        };
        let reply = self
            .http
            .send_json(Method::POST, &target, &json!({ "displayName": name }))?
            .ok()?;
        Ok(reply.json::<Id>()?.id)
    }

    /// Renames a folder and moves it under `parent` (`None`: the top), each
    /// only when it differs from what the folder has.
    pub(crate) fn rename_folder(
        &self,
        id: &str,
        parent: Option<&str>,
        name: &str,
    ) -> Result<(), RemoteError> {
        let target = format!("/me/mailFolders/{}", segment(id));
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
    /// to Deleted Items.
    pub(crate) fn delete_folder(&self, id: &str) -> Result<(), RemoteError> {
        let target = format!("/me/mailFolders/{}/permanentDelete", segment(id));
        self.http.send_empty(Method::POST, &target)?.ok()?;
        Ok(())
    }
}
