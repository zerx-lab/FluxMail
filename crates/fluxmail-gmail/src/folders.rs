//! Gmail mailboxes are views over labels. User labels encode their hierarchy in their names.

use std::collections::{HashMap, HashSet};

use fluxmail_engine::{RemoteError, RemoteFolder};
use fluxmail_proto::MailboxRole;
use serde::Deserialize;
use serde_json::json;

use crate::http::{Http, protocol, segment};

/// Gmail's All Mail view has no label id in the API.
pub(crate) const ALL: &str = "ALL";

#[derive(Deserialize)]
struct Id {
    id: String,
}

#[derive(Deserialize)]
struct Labels {
    #[serde(default)]
    labels: Vec<Label>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Label {
    id: String,
    name: String,
    #[serde(rename = "type")]
    kind: String,
    messages_total: Option<u32>,
    messages_unread: Option<u32>,
}

impl Label {
    fn role(&self) -> Option<MailboxRole> {
        match self.kind.as_str() {
            "user" => Some(MailboxRole::Other),
            "system" => match self.id.as_str() {
                "INBOX" => Some(MailboxRole::Inbox),
                "DRAFT" => Some(MailboxRole::Drafts),
                "SENT" => Some(MailboxRole::Sent),
                "SPAM" => Some(MailboxRole::Junk),
                "TRASH" => Some(MailboxRole::Trash),
                _ => None,
            },
            _ => None,
        }
    }

    fn counts(&self) -> (u32, u32) {
        (
            self.messages_total.unwrap_or_default(),
            self.messages_unread.unwrap_or_default(),
        )
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Estimate {
    #[serde(default)]
    result_size_estimate: u32,
}

fn label_path(id: &str) -> String {
    format!("/labels/{}", segment(id))
}

fn folder_labels(http: &Http) -> Result<Vec<Label>, RemoteError> {
    Ok(http.get::<Labels>("/labels")?.labels)
}

pub(crate) fn folders(http: &Http) -> Result<Vec<RemoteFolder>, RemoteError> {
    let labels = folder_labels(http)?;
    let by_name: HashMap<_, _> = labels
        .iter()
        .filter(|label| label.kind == "user")
        .map(|label| (label.name.as_str(), label.id.as_str()))
        .collect();
    let mut folders = Vec::with_capacity(labels.len() + 1);
    for label in &labels {
        let Some(role) = label.role() else { continue };
        let (parent, name) = if role == MailboxRole::Other {
            label
                .name
                .rsplit_once('/')
                .and_then(|(prefix, name)| Some((*by_name.get(prefix)?, name)))
                .map_or((None, label.name.as_str()), |(id, name)| (Some(id), name))
        } else {
            (None, label.name.as_str())
        };
        // labels.list normally omits message counts. A label can disappear
        // between the listing and the detail request.
        let (total, unread) = if label.messages_total.is_some() && label.messages_unread.is_some() {
            label.counts()
        } else {
            let Some(details) = http.get_optional::<Label>(&label_path(&label.id))? else {
                continue;
            };
            details.counts()
        };
        folders.push(RemoteFolder {
            id: label.id.clone(),
            parent: parent.map(str::to_owned),
            name: name.to_owned(),
            role: Some(role),
            total,
            unread,
            subscribed: true,
        });
    }

    // All Mail excludes Spam and Trash, the default for messages.list.
    // Its counts are estimates because it has no labels.get resource.
    let total = http
        .get::<Estimate>("/messages?maxResults=1")?
        .result_size_estimate;
    let unread = http
        .get::<Estimate>("/messages?maxResults=1&labelIds=UNREAD")?
        .result_size_estimate;
    folders.push(RemoteFolder {
        id: ALL.to_owned(),
        parent: None,
        name: "All Mail".to_owned(),
        role: Some(MailboxRole::All),
        total,
        unread: unread.min(total),
        subscribed: true,
    });
    Ok(folders)
}

fn user_label<'a>(labels: &'a [Label], id: &str) -> Result<&'a Label, RemoteError> {
    if id == ALL {
        return Err(protocol("Gmail All Mail is a system folder"));
    }
    match labels.iter().find(|label| label.id == id) {
        Some(label) if label.kind == "user" => Ok(label),
        Some(_) => Err(protocol("Gmail system labels cannot be changed")),
        None => Err(protocol("the Gmail label no longer exists")),
    }
}

fn full_name(parent: Option<&Label>, name: &str) -> Result<String, RemoteError> {
    if name.trim().is_empty() || name.contains('/') || name.chars().any(char::is_control) {
        return Err(protocol("invalid Gmail label name"));
    }
    Ok(match parent {
        Some(parent) => format!("{}/{name}", parent.name),
        None => name.to_owned(),
    })
}

pub(crate) fn create_folder(
    http: &Http,
    parent: Option<&str>,
    name: &str,
) -> Result<String, RemoteError> {
    let parent = parent
        .map(|id| {
            if id == ALL {
                return Err(protocol("Gmail All Mail cannot have child labels"));
            }
            let label: Label = http.get(&label_path(id))?;
            if label.kind != "user" {
                return Err(protocol("Gmail system labels cannot have child labels"));
            }
            Ok(label)
        })
        .transpose()?;
    let name = full_name(parent.as_ref(), name)?;
    Ok(http.post::<Id>("/labels", &json!({"name": name}))?.id)
}

pub(crate) fn rename_folder(
    http: &Http,
    id: &str,
    parent: Option<&str>,
    name: &str,
) -> Result<(), RemoteError> {
    let labels = folder_labels(http)?;
    let current = user_label(&labels, id)?;
    let parent = parent.map(|id| user_label(&labels, id)).transpose()?;
    let name = full_name(parent, name)?;
    if current.name == name {
        return Ok(());
    }
    let prefix = format!("{}/", current.name);
    if parent.is_some_and(|parent| parent.id == id || parent.name.starts_with(&prefix)) {
        return Err(protocol("a Gmail label cannot move below itself"));
    }
    let occupied: HashSet<_> = labels.iter().map(|label| label.name.as_str()).collect();
    let mut changes = Vec::new();
    for label in &labels {
        if label.kind == "user"
            && let Some(suffix) = label.name.strip_prefix(&prefix)
        {
            changes.push((label.id.as_str(), format!("{name}/{suffix}")));
        }
    }
    changes.push((id, name));
    if changes
        .iter()
        .any(|(_, name)| occupied.contains(name.as_str()))
    {
        return Err(protocol("a Gmail label already has the requested name"));
    }
    // Each label has its own flat name. Rename the parent last, so a retry
    // after an interrupted request can still find any remaining descendants.
    for (id, name) in changes {
        http.patch::<Id>(&label_path(id), &json!({"name": name}))?;
    }
    Ok(())
}

pub(crate) fn delete_folder(http: &Http, id: &str) -> Result<(), RemoteError> {
    if id == ALL {
        return Err(protocol("Gmail All Mail is a system folder"));
    }
    let path = label_path(id);
    let Some(label) = http.get_optional::<Label>(&path)? else {
        return Ok(());
    };
    if label.kind != "user" {
        return Err(protocol("Gmail system labels cannot be deleted"));
    }
    // Gmail removes the label from its messages. They may belong to other
    // folders, so deleting a label must never destroy those messages.
    http.delete(&path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{serve, serve_checked};

    #[test]
    fn user_label_paths_and_system_roles_are_listed_as_mailboxes() {
        let (http, server) = serve(vec![
            (
                "GET",
                "/labels",
                200,
                json!({"labels": [
                    {"id": "INBOX", "name": "INBOX", "type": "system"},
                    {"id": "UNREAD", "name": "UNREAD", "type": "system"},
                    {"id": "Label_1", "name": "Projects", "type": "user"},
                    {"id": "Label_2", "name": "Projects/Dec", "type": "user"}
                ]}),
            ),
            (
                "GET",
                "/labels/INBOX",
                200,
                json!({
                    "id": "INBOX", "name": "INBOX", "type": "system", "messagesTotal": 7, "messagesUnread": 3
                }),
            ),
            (
                "GET",
                "/labels/Label_1",
                200,
                json!({"id": "Label_1", "name": "Projects", "type": "user"}),
            ),
            (
                "GET",
                "/labels/Label_2",
                200,
                json!({"id": "Label_2", "name": "Projects/Dec", "type": "user"}),
            ),
            (
                "GET",
                "/messages?maxResults=1",
                200,
                json!({"resultSizeEstimate": 9}),
            ),
            (
                "GET",
                "/messages?maxResults=1&labelIds=UNREAD",
                200,
                json!({"resultSizeEstimate": 5}),
            ),
        ]);
        let folders = folders(&http).unwrap();
        server.join().unwrap();
        let folder = |id| folders.iter().find(|folder| folder.id == id).unwrap();
        assert_eq!(folder("INBOX").role, Some(MailboxRole::Inbox));
        assert_eq!(folder("INBOX").unread, 3);
        assert_eq!(folder("Label_2").parent.as_deref(), Some("Label_1"));
        assert_eq!(folder("Label_2").name, "Dec");
        assert_eq!(folder(ALL).role, Some(MailboxRole::All));
        assert!(folders.iter().all(|folder| folder.id != "UNREAD"));
    }

    #[test]
    fn renaming_a_parent_updates_descendants_without_renaming_a_matching_prefix() {
        let (http, server) = serve_checked(vec![
            (
                "GET",
                "/labels",
                None,
                200,
                json!({"labels": [
                    {"id": "Label_1", "name": "Old", "type": "user"},
                    {"id": "Label_2", "name": "Old/Child", "type": "user"},
                    {"id": "Label_3", "name": "Older", "type": "user"},
                    {"id": "Label_4", "name": "Parent", "type": "user"}
                ]}),
            ),
            (
                "PATCH",
                "/labels/Label_2",
                Some(json!({"name": "Parent/New/Child"})),
                200,
                json!({"id": "Label_2"}),
            ),
            (
                "PATCH",
                "/labels/Label_1",
                Some(json!({"name": "Parent/New"})),
                200,
                json!({"id": "Label_1"}),
            ),
        ]);
        rename_folder(&http, "Label_1", Some("Label_4"), "New").unwrap();
        server.join().unwrap();
    }
}
