//! Gmail mailboxes are views over labels. User labels encode their hierarchy in their names.

use std::collections::{HashMap, HashSet};

use fluxmail_engine::{Error, RemoteError, RemoteFolder};
use fluxmail_proto::{MailboxColor, MailboxRole};
use serde::{Deserialize, Serialize};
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
    color: Option<Color>,
    messages_unread: Option<u32>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Color {
    text_color: String,
    background_color: String,
}

impl From<Color> for MailboxColor {
    fn from(color: Color) -> Self {
        Self {
            text: color.text_color,
            background: color.background_color,
        }
    }
}

// Gmail REST label Color values, shared by textColor and backgroundColor.
const PALETTE: &str = "\
000000 434343 666666 999999 cccccc efefef f3f3f3 ffffff \
fb4c2f ffad47 fad165 16a766 43d692 4a86e8 a479e2 f691b3 \
f6c5be ffe6c7 fef1d1 b9e4d0 c6f3de c9daf8 e4d7f5 fcdee8 \
efa093 ffd6a2 fce8b3 89d3b2 a0eac9 a4c2f4 d0bcf1 fbc8d9 \
e66550 ffbc6b fcda83 44b984 68dfa9 6d9eeb b694e8 f7a7c0 \
cc3a21 eaa041 f2c960 149e60 3dc789 3c78d8 8e63ce e07798 \
ac2b16 cf8933 d5ae49 0b804b 2a9c68 285bac 653e9b b65775 \
822111 a46a21 aa8831 076239 1a764d 1c4587 41236d 83334c \
464646 e7e7e7 0d3472 b6cff5 0d3b44 98d7e4 3d188e e3d7ff \
711a36 fbd3e0 8a1c0a f2b2a8 7a2e0b ffc8af 7a4706 ffdeb5 \
594c05 fbe983 684e07 fdedc1 0b4f30 b3efd3 04502e a2dcc1 \
c2c2c2 4986e7 2da2bb b99aff 994a64 f691b2 ff7537 ffad46 \
662e37 ebdbde cca6ac 094228 42d692 16a765";

fn palette(value: &str) -> Result<String, Error> {
    let valid = value.strip_prefix('#').is_some_and(|value| {
        PALETTE
            .split_ascii_whitespace()
            .any(|entry| value.eq_ignore_ascii_case(entry))
    });
    if !valid {
        return Err(Error::InvalidMailboxColor);
    }
    Ok(value.to_ascii_lowercase())
}

pub(crate) fn set_color(
    http: &Http,
    id: &str,
    color: Option<&MailboxColor>,
) -> Result<Option<MailboxColor>, Error> {
    if !id.starts_with("Label_") {
        return Err(crate::http::unsupported("Gmail system labels cannot have colors").into());
    }
    let color = color
        .map(|color| -> Result<_, Error> {
            Ok(Color {
                text_color: palette(&color.text)?,
                background_color: palette(&color.background)?,
            })
        })
        .transpose()?;
    #[derive(Deserialize)]
    struct Updated {
        color: Option<Color>,
    }
    let updated: Updated = http.patch(&label_path(id), &json!({"color":color}))?;
    Ok(updated.color.map(Into::into))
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

/// The account's own labels as `(id, name)`; the system labels are left out.
pub(crate) fn user_labels(http: &Http) -> Result<Vec<(String, String)>, RemoteError> {
    Ok(folder_labels(http)?
        .into_iter()
        .filter(|label| label.kind == "user")
        .map(|label| (label.id, label.name))
        .collect())
}

#[cfg(test)]
pub(crate) fn folders(http: &Http) -> Result<Vec<RemoteFolder>, RemoteError> {
    Ok(folders_and_labels(http)?.0)
}

/// The folders and the names of the account's user labels, by label id.
pub(crate) fn folders_and_labels(
    http: &Http,
) -> Result<(Vec<RemoteFolder>, HashMap<String, String>), RemoteError> {
    let labels = folder_labels(http)?;
    let names: HashMap<String, String> = labels
        .iter()
        .filter(|label| label.kind == "user")
        .map(|label| (label.id.clone(), label.name.clone()))
        .collect();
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
        let ((total, unread), color) =
            if label.messages_total.is_some() && label.messages_unread.is_some() {
                (label.counts(), label.color.clone())
            } else {
                let Some(details) = http.get_optional::<Label>(&label_path(&label.id))? else {
                    continue;
                };
                (details.counts(), label.color.clone().or(details.color))
            };
        folders.push(RemoteFolder {
            id: label.id.clone(),
            parent: parent.map(str::to_owned),
            name: name.to_owned(),
            role: Some(role),
            total,
            unread,
            subscribed: true,
            color: color.map(Into::into),
            shared: false,
            rights: None,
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
        color: None,
        shared: false,
        rights: None,
    });
    Ok((folders, names))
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
    fn patches_palette_colors_and_rejects_unknown_colors() {
        let text = format!("#{}", "ffffff");
        let background = format!("#{}", "16a766");
        let wire = json!({"color":{"textColor":text,"backgroundColor":background}});
        let color = MailboxColor { text, background };
        let invalid = MailboxColor {
            text: "red".into(),
            background: color.background.clone(),
        };
        let (http, server) = serve_checked(vec![(
            "PATCH",
            "/labels/Label_1",
            Some(wire.clone()),
            200,
            wire,
        )]);
        let failure =
            fluxmail_proto::Failure::from(set_color(&http, "Label_1", Some(&invalid)).unwrap_err());
        assert_eq!(failure.kind, fluxmail_proto::FailureKind::InvalidInput);
        assert_eq!(
            set_color(&http, "Label_1", Some(&color)).unwrap(),
            Some(color)
        );
        server.join().unwrap();
    }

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
                    {"id": "Label_2", "name": "Projects/Dec", "type": "user",
                     "color": {"textColor": format!("#{}", "ffffff"), "backgroundColor": format!("#{}", "16a766")}}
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
        assert_eq!(
            folder("Label_2").color.as_ref().unwrap().background,
            format!("#{}", "16a766")
        );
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
