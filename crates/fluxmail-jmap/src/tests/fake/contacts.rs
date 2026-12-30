//! The fake server's contacts (RFC 9610): address books and contact cards,
//! with `ContactCard/changes` and PatchObject updates as a server does them.

use std::collections::BTreeMap;

use serde_json::{Map, Value, json};

use super::{ACCOUNT, Fault, History, Kind, Model, fault, format_utc, strings};

/// What the server keeps of the account's contacts.
#[derive(Default)]
pub(in crate::tests) struct Contacts {
    /// Address books by id: name and whether it is the default one.
    books: BTreeMap<String, (String, bool)>,
    /// The next `ContactCard/set` finds this card changed by somebody
    /// else first, and refuses with `stateMismatch`.
    pub(in crate::tests) race: Option<String>,
    /// Somebody else removes this card before the next query for a later
    /// page is answered.
    pub(in crate::tests) removed_between_pages: Option<String>,
    cards: BTreeMap<String, Value>,
    log: History,
}

impl Contacts {
    pub(in crate::tests) fn add_book(&mut self, id: &str, name: &str, default: bool) {
        self.books.insert(id.to_owned(), (name.to_owned(), default));
    }

    /// Writes `card` as the server's own change: it gets the id `id` and a
    /// new state.
    pub(in crate::tests) fn put_card(&mut self, id: &str, mut card: Value) {
        card["id"] = json!(id);
        let kind = if self.cards.insert(id.to_owned(), card).is_some() {
            Kind::Updated
        } else {
            Kind::Created
        };
        self.log.record(id, kind);
    }

    pub(in crate::tests) fn remove_card(&mut self, id: &str) {
        if self.cards.remove(id).is_some() {
            self.log.record(id, Kind::Destroyed);
        }
    }

    pub(in crate::tests) fn card(&self, id: &str) -> Option<&Value> {
        self.cards.get(id)
    }

    pub(in crate::tests) fn count(&self) -> usize {
        self.cards.len()
    }

    /// Makes every state before now one the server cannot calculate changes
    /// from.
    pub(in crate::tests) fn forget_history(&mut self) {
        self.log.forget();
    }

    fn state(&self) -> String {
        format!("c{}", self.log.state)
    }
}

/// Applies the PatchObject `patch` (RFC 8620 §5.3) to `card`: each path
/// reaches into objects that exist, and a `null` removes.
fn apply(card: &mut Value, patch: &Map<String, Value>) -> Result<(), String> {
    for (path, value) in patch {
        let parts: Vec<String> = path
            .split('/')
            .map(|part| part.replace("~1", "/").replace("~0", "~"))
            .collect();
        let Some((last, parents)) = parts.split_last() else {
            return Err(path.clone());
        };
        let mut at = &mut *card;
        for part in parents {
            at = at
                .get_mut(part.as_str())
                .filter(|inner| inner.is_object())
                .ok_or_else(|| format!("{path}: {part} is not there"))?;
        }
        let Some(object) = at.as_object_mut() else {
            return Err(path.clone());
        };
        if value.is_null() {
            object.remove(last);
        } else {
            object.insert(last.clone(), value.clone());
        }
    }
    Ok(())
}

impl Model {
    pub(super) fn address_book_get(&self) -> Value {
        let list: Vec<Value> = self
            .contacts
            .books
            .iter()
            .map(|(id, (name, default))| {
                json!({
                    "id": id, "name": name, "isDefault": default, "isSubscribed": true,
                    "description": null, "sortOrder": 0,
                })
            })
            .collect();
        json!({ "accountId": ACCOUNT, "state": "b1", "list": list, "notFound": [] })
    }

    pub(super) fn card_get(&self, args: &Value) -> Value {
        let (mut list, mut not_found) = (Vec::new(), Vec::new());
        match args.get("ids") {
            Some(Value::Array(ids)) => {
                for id in strings(ids) {
                    match self.contacts.cards.get(&id) {
                        Some(card) => list.push(card.clone()),
                        None => not_found.push(id),
                    }
                }
            }
            _ => list.extend(self.contacts.cards.values().cloned()),
        }
        json!({
            "accountId": ACCOUNT, "state": self.contacts.state(), "list": list,
            "notFound": not_found,
        })
    }

    pub(super) fn card_changes(&self, args: &Value) -> Result<Value, Fault> {
        self.contacts.log.changes(args, 'c')
    }

    /// `ContactCard/query` filtered by `inAddressBook` and `uid`, in id
    /// order, a page at a time.
    pub(super) fn card_query(&mut self, args: &Value) -> Result<Value, Fault> {
        let filter = &args["filter"];
        for key in filter.as_object().into_iter().flat_map(Map::keys) {
            if !matches!(key.as_str(), "inAddressBook" | "uid") {
                return Err(fault("unsupportedFilter", key));
            }
        }
        if args["position"]
            .as_u64()
            .is_some_and(|position| position > 0)
            && let Some(id) = self.contacts.removed_between_pages.take()
        {
            self.contacts.remove_card(&id);
        }
        let hits: Vec<&String> = self
            .contacts
            .cards
            .iter()
            .filter(|(_, card)| {
                filter["inAddressBook"]
                    .as_str()
                    .is_none_or(|book| card["addressBookIds"][book] == true)
                    && filter.get("uid").is_none_or(|uid| card["uid"] == *uid)
            })
            .map(|(id, _)| id)
            .collect();
        let position = args["position"]
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .unwrap_or(0);
        let limit = args["limit"]
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .unwrap_or(usize::MAX)
            .min(self.config.max_query_limit.unwrap_or(usize::MAX));
        let page: Vec<&String> = hits.iter().skip(position).take(limit).copied().collect();
        let mut answer = json!({
            "accountId": ACCOUNT, "queryState": self.contacts.state(),
            "canCalculateChanges": false, "position": position, "ids": page,
        });
        if args["calculateTotal"] == true {
            answer["total"] = json!(hits.len());
        }
        Ok(answer)
    }

    pub(super) fn card_set(&mut self, args: &Value) -> Result<Value, Fault> {
        if let Some(id) = self.contacts.race.take() {
            // Somebody else wrote between the client's read and its write.
            if let Some(card) = self.contacts.cards.get(&id).cloned() {
                self.contacts.put_card(&id, card);
            }
            return Err(fault("stateMismatch", "the state moved"));
        }
        let old = self.contacts.state();
        if args
            .get("ifInState")
            .is_some_and(|wanted| *wanted != old.as_str())
        {
            return Err(fault("stateMismatch", "the state moved"));
        }
        let (mut created, mut updated, mut destroyed) = (Map::new(), Map::new(), Vec::new());
        let (mut not_created, mut not_updated, mut not_destroyed) =
            (Map::new(), Map::new(), Map::new());
        for (key, spec) in args["create"].as_object().cloned().unwrap_or_default() {
            let books_ok = spec["addressBookIds"].as_object().is_some_and(|books| {
                !books.is_empty() && books.keys().all(|id| self.contacts.books.contains_key(id))
            });
            if !books_ok {
                not_created.insert(
                    key,
                    json!({"type": "invalidProperties", "properties": ["addressBookIds"]}),
                );
                continue;
            }
            let id = self.next_id("nc");
            let mut card = spec;
            card["updated"] = json!(format_utc(self.clock));
            card["id"] = json!(id);
            self.contacts.cards.insert(id.clone(), card);
            self.contacts.log.record(&id, Kind::Created);
            created.insert(key, json!({ "id": id }));
        }
        for (id, patch) in args["update"].as_object().cloned().unwrap_or_default() {
            let Some(mut card) = self.contacts.cards.get(&id).cloned() else {
                not_updated.insert(id, json!({"type": "notFound"}));
                continue;
            };
            let patch = patch.as_object().cloned().unwrap_or_default();
            if let Err(path) = apply(&mut card, &patch) {
                not_updated.insert(id, json!({"type": "invalidPatch", "description": path}));
                continue;
            }
            card["updated"] = json!(format_utc(self.clock));
            self.contacts.cards.insert(id.clone(), card);
            self.contacts.log.record(&id, Kind::Updated);
            updated.insert(id, Value::Null);
        }
        for id in strings(args["destroy"].as_array().map_or(&[], Vec::as_slice)) {
            if self.contacts.cards.remove(&id).is_some() {
                self.contacts.log.record(&id, Kind::Destroyed);
                destroyed.push(id);
            } else {
                not_destroyed.insert(id, json!({"type": "notFound"}));
            }
        }
        Ok(json!({
            "accountId": ACCOUNT, "oldState": old, "newState": self.contacts.state(),
            "created": created, "updated": updated, "destroyed": destroyed,
            "notCreated": not_created, "notUpdated": not_updated,
            "notDestroyed": not_destroyed,
        }))
    }
}
