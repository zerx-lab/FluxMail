//! Sharing mailboxes (RFC 9670): the principals a mailbox can be shared
//! with, and a mailbox's `shareWith` as the engine's access list.
//!
//! The engine's access lists are IMAP's (RFC 4314): an identifier and
//! rights letters. Here the identifier is a principal id and the letters
//! stand for groups of JMAP mailbox rights:
//!
//! | letters | JMAP rights                    |
//! |---------|--------------------------------|
//! | `lr`    | `mayReadItems`                 |
//! | `s`     | `maySetSeen`                   |
//! | `w`     | `maySetKeywords`               |
//! | `i`     | `mayAddItems`                  |
//! | `p`     | `maySubmit`                    |
//! | `k`     | `mayCreateChild`               |
//! | `x`     | `mayRename` and `mayDelete`    |
//! | `te`    | `mayRemoveItems`               |
//! | `a`     | `mayAdmin`                     |
//!
//! A group is all or nothing: JMAP cannot grant lookup without read, so a
//! rights string that names part of a group, or a letter outside the
//! table, is refused rather than guessed at. A group the server grants only
//! in part, and rights outside the table, have no letters: they are listed
//! by name and no change touches them.

use std::collections::BTreeMap;

use fluxmail_engine::RemoteError;
use fluxmail_proto::{AclEntry, AclRights, PrincipalKind, SharingPrincipal};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::api::{
    Batch, GetResult, SetResult, nullable, pointer_escape, protocol, single, unsupported,
};
use crate::client::JmapSession;

/// Groups of RFC 4314 letters and the JMAP rights each stands for, in the
/// order a server lists letters (`lrswipkxtea`).
const GROUPS: [(&str, &[&str]); 9] = [
    ("lr", &["mayReadItems"]),
    ("s", &["maySetSeen"]),
    ("w", &["maySetKeywords"]),
    ("i", &["mayAddItems"]),
    ("p", &["maySubmit"]),
    ("k", &["mayCreateChild"]),
    ("x", &["mayRename", "mayDelete"]),
    ("te", &["mayRemoveItems"]),
    ("a", &["mayAdmin"]),
];

/// A `Principal` (RFC 9670 §2) as `Principal/get` returns it.
#[derive(Debug, Deserialize)]
struct PrincipalDoc {
    id: String,
    #[serde(default, rename = "type")]
    kind: String,
    #[serde(default, deserialize_with = "nullable")]
    name: String,
    #[serde(default)]
    email: Option<String>,
}

impl PrincipalDoc {
    fn into_principal(self) -> SharingPrincipal {
        SharingPrincipal {
            id: self.id,
            kind: match self.kind.as_str() {
                "individual" => PrincipalKind::Individual,
                "group" => PrincipalKind::Group,
                "resource" => PrincipalKind::Resource,
                "location" => PrincipalKind::Location,
                _ => PrincipalKind::Other,
            },
            name: self.name,
            email: self.email.filter(|email| !email.is_empty()),
        }
    }
}

/// A mailbox as far as its sharing goes.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ShareDoc {
    #[serde(default, deserialize_with = "nullable")]
    share_with: BTreeMap<String, BTreeMap<String, bool>>,
}

/// The letters, in the server's order, of the rights in `rights`: a group
/// whose every JMAP right is granted.
fn letters(rights: &BTreeMap<String, bool>) -> String {
    let granted = |right: &&str| rights.get(*right).copied().unwrap_or(false);
    GROUPS
        .iter()
        .filter(|(_, group)| group.iter().all(granted))
        .flat_map(|(letters, _)| letters.chars())
        .collect()
}

/// The rights in `rights` that [`letters`] leaves out, by name.
fn others(rights: &BTreeMap<String, bool>) -> Vec<String> {
    let stated = letters(rights);
    rights
        .iter()
        .filter(|(_, granted)| **granted)
        .map(|(right, _)| right)
        .filter(|right| {
            !GROUPS.iter().any(|(group, names)| {
                names.contains(&right.as_str()) && group.chars().all(|ch| stated.contains(ch))
            })
        })
        .cloned()
        .collect()
}

/// The sorted letters of `raw`, each belonging to a whole group.
fn parse_letters(raw: &str) -> Result<Vec<char>, RemoteError> {
    let mut wanted: Vec<char> = Vec::new();
    for letter in raw.chars() {
        if !GROUPS.iter().any(|(group, _)| group.contains(letter)) {
            return Err(unsupported(format!(
                "a JMAP server has no right for '{letter}'"
            )));
        }
        if !wanted.contains(&letter) {
            wanted.push(letter);
        }
    }
    for (group, _) in GROUPS {
        let named = group
            .chars()
            .filter(|letter| wanted.contains(letter))
            .count();
        if named != 0 && named != group.len() {
            return Err(unsupported(format!(
                "a JMAP server shares the rights '{group}' together"
            )));
        }
    }
    Ok(wanted)
}

/// The JMAP rights that `rights` turns on or off for someone who has
/// `current`: it replaces the letters they have, or with a leading `+` or
/// `-` adds to or takes from them.
fn changes(
    current: &BTreeMap<String, bool>,
    rights: &str,
) -> Result<Vec<(&'static str, bool)>, RemoteError> {
    let (named_to, others_to, raw) = if let Some(raw) = rights.strip_prefix('+') {
        (true, None, raw)
    } else if let Some(raw) = rights.strip_prefix('-') {
        (false, None, raw)
    } else {
        (true, Some(false), rights)
    };
    let named = parse_letters(raw)?;
    let held = letters(current);
    let mut changed = Vec::new();
    for (group, names) in GROUPS {
        let has = |letters: &str| group.chars().all(|letter| letters.contains(letter));
        let to = if group.chars().all(|letter| named.contains(&letter)) {
            Some(named_to)
        } else {
            // A group held in part has no letter to replace.
            others_to.filter(|_| has(&held))
        };
        let Some(to) = to else { continue };
        changed.extend(
            names
                .iter()
                .filter(|right| current.get(**right).copied().unwrap_or(false) != to)
                .map(|right| (*right, to)),
        );
    }
    Ok(changed)
}

/// The `ShareRights` object for someone new who gets the rights `granted`:
/// every right stated.
fn share_rights(granted: &[(&str, bool)]) -> Value {
    let mut object = Map::new();
    for right in GROUPS.iter().flat_map(|(_, rights)| *rights) {
        object.insert(
            (*right).to_owned(),
            Value::Bool(granted.contains(&(*right, true))),
        );
    }
    Value::Object(object)
}

impl JmapSession {
    /// The account `Principal/get` is asked of; a server without the
    /// sharing capability has none.
    fn principals_account(&self) -> Result<String, RemoteError> {
        self.session.principals_account.clone().ok_or_else(|| {
            unsupported("the server does not share mailboxes (no JMAP principals capability)")
        })
    }

    /// The principals mailboxes can be shared with (`Principal/get`).
    pub(crate) fn principals(&mut self) -> Result<Vec<SharingPrincipal>, RemoteError> {
        let account = self.principals_account()?;
        let mut batch = Batch::new();
        let call = batch.call(
            "Principal/get",
            &account,
            json!({ "ids": null, "properties": ["id", "type", "name", "email"] }),
        );
        let reply = self.run(&batch)?;
        let got: GetResult<PrincipalDoc> = reply.require(&call)?;
        Ok(got
            .list
            .into_iter()
            .map(PrincipalDoc::into_principal)
            .collect())
    }

    /// Who the mailbox `folder` is shared with: its `shareWith`, an entry
    /// per principal that has any right.
    pub(crate) fn folder_acl(&mut self, folder: &str) -> Result<Vec<AclEntry>, RemoteError> {
        self.principals_account()?;
        let shared = self.share_with(folder)?;
        Ok(shared
            .into_iter()
            .map(|(identifier, rights)| AclEntry {
                rights: letters(&rights),
                others: others(&rights),
                identifier,
            })
            .filter(|entry| !entry.rights.is_empty() || !entry.others.is_empty())
            .collect())
    }

    /// The groups of rights that can be given to a principal.
    pub(crate) fn folder_acl_rights(
        &self,
        _folder: &str,
        _identifier: &str,
    ) -> Result<AclRights, RemoteError> {
        self.principals_account()?;
        Ok(AclRights {
            required: String::new(),
            optional: GROUPS
                .iter()
                .map(|(group, _)| (*group).to_owned())
                .collect(),
        })
    }

    /// Changes what `identifier` (a principal id) may do in `folder`: only
    /// the rights that differ are written (`shareWith/<id>/<right>`), so
    /// that those without letters stay. No rights at all stop sharing.
    pub(crate) fn set_folder_acl(
        &mut self,
        folder: &str,
        identifier: &str,
        rights: &str,
    ) -> Result<(), RemoteError> {
        self.principals_account()?;
        if identifier.starts_with('-') {
            return Err(unsupported(
                "a JMAP server has no entries that take rights away",
            ));
        }
        let mut shared = self.share_with(folder)?;
        let path = format!("shareWith/{}", pointer_escape(identifier));
        let Some(mut current) = shared.remove(identifier) else {
            let granted = changes(&BTreeMap::new(), rights)?;
            if granted.is_empty() {
                return Ok(());
            }
            return self.update_sharing(folder, single(&path, share_rights(&granted)));
        };
        let changed = changes(&current, rights)?;
        if changed.is_empty() && !rights.is_empty() {
            return Ok(());
        }
        current.extend(
            changed
                .iter()
                .map(|(right, granted)| ((*right).to_owned(), *granted)),
        );
        let patch = if rights.is_empty() || !current.values().any(|granted| *granted) {
            single(&path, Value::Null)
        } else {
            changed
                .into_iter()
                .map(|(right, granted)| (format!("{path}/{right}"), Value::Bool(granted)))
                .collect::<Map<_, _>>()
                .into()
        };
        self.update_sharing(folder, patch)
    }

    /// Stops sharing `folder` with `identifier`.
    pub(crate) fn delete_folder_acl(
        &mut self,
        folder: &str,
        identifier: &str,
    ) -> Result<(), RemoteError> {
        self.principals_account()?;
        let path = format!("shareWith/{}", pointer_escape(identifier));
        self.update_sharing(folder, single(&path, Value::Null))
    }

    fn share_with(
        &mut self,
        folder: &str,
    ) -> Result<BTreeMap<String, BTreeMap<String, bool>>, RemoteError> {
        let account = self.account();
        let mut batch = Batch::new();
        batch.uses_sharing();
        let call = batch.call(
            "Mailbox/get",
            &account,
            json!({ "ids": [folder], "properties": ["shareWith"] }),
        );
        let reply = self.run(&batch)?;
        let got: GetResult<ShareDoc> = reply.require(&call)?;
        got.list
            .into_iter()
            .next()
            .map(|doc| doc.share_with)
            .ok_or_else(|| protocol(format!("the server has no mailbox {folder}")))
    }

    fn update_sharing(&mut self, folder: &str, patch: Value) -> Result<(), RemoteError> {
        let account = self.account();
        let mut batch = Batch::new();
        batch.uses_sharing();
        let call = batch.call(
            "Mailbox/set",
            &account,
            single("update", single(folder, patch)),
        );
        let reply = self.run(&batch)?;
        let set: SetResult = reply.require(&call)?;
        match set.not_updated.get(folder) {
            Some(error) => Err(error.describe(&format!("cannot share folder {folder}"))),
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rights(granted: &[&str]) -> BTreeMap<String, bool> {
        granted
            .iter()
            .map(|right| ((*right).to_owned(), true))
            .collect()
    }

    #[test]
    fn rights_become_letters_in_the_servers_order() {
        let all = rights(&[
            "mayAdmin",
            "mayReadItems",
            "mayRemoveItems",
            "mayRename",
            "mayDelete",
            "maySetSeen",
        ]);
        assert_eq!(letters(&all), "lrsxtea");
        assert!(others(&all).is_empty());
        // Rename without delete is no `x`: the letter means both.
        let partial = rights(&["mayRename", "mayReadItems", "example.com:mayPin"]);
        assert_eq!(letters(&partial), "lr");
        assert_eq!(others(&partial), ["example.com:mayPin", "mayRename"]);
    }

    #[test]
    fn a_replacement_or_a_change_names_whole_groups() {
        let current = rights(&["mayReadItems", "maySetSeen", "mayRename"]);
        let changed = |rights| changes(&current, rights).unwrap();
        assert_eq!(
            changed("lrw"),
            [("maySetSeen", false), ("maySetKeywords", true)]
        );
        assert_eq!(changed("+lri"), [("mayAddItems", true)]);
        assert_eq!(changed("-lr"), [("mayReadItems", false)]);
        // The half of `x` they lack completes it.
        assert_eq!(changed("+x"), [("mayDelete", true)]);
        assert_eq!(changed("lrs"), []);
        for bad in ["l", "+t", "lrd", "-1"] {
            assert!(changes(&current, bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn share_rights_state_every_right() {
        let object = share_rights(&[
            ("mayReadItems", true),
            ("mayRename", true),
            ("mayDelete", true),
        ]);
        assert_eq!(object["mayReadItems"], true);
        assert_eq!(object["mayRename"], true);
        assert_eq!(object["mayDelete"], true);
        assert_eq!(object["mayAddItems"], false);
        assert_eq!(object.as_object().map(Map::len), Some(10));
    }
}
