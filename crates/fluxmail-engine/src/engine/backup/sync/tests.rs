use fluxmail_proto::{
    AccountId, Bytes, Command, ContactFields, EmailAddress, Event, IdentityFields, KeywordHue,
    MailboxRole, MatchKind, NewAccount, Query, Response, Rule, RuleAction, RuleCondition,
    ServerSettings, SettingsApplied, SettingsMerge, TextMatch,
};

use crate::Engine;
use crate::Storage;
use crate::testing::{Fixture, PASSWORD, manual_sync, settings};

const ADA: &str = "ada@example.com";
const BOB: &str = "bob@example.com";

fn address(text: &str) -> EmailAddress {
    EmailAddress::parse(text).unwrap()
}

/// One of the person's devices.
struct Device {
    fx: Fixture,
    engine: Engine,
    state: Option<Bytes>,
    left_out: Vec<EmailAddress>,
}

impl Device {
    fn new() -> Self {
        let fx = Fixture::new();
        let engine = Engine::new(fx.services(), manual_sync(50));
        Self {
            fx,
            engine,
            state: None,
            left_out: Vec::new(),
        }
    }

    fn with_account(email: &str) -> Self {
        let device = Self::new();
        device.add_account(email);
        device
    }

    /// An account with settings and the identity every account has.
    fn add_account(&self, email: &str) -> AccountId {
        let (account, _) = self
            .fx
            .storage
            .clone()
            .insert_account_with_identity(&NewAccount {
                address: address(email),
                display_name: "Local name".to_owned(),
            })
            .unwrap();
        self.fx.secrets.put_password(account.id, PASSWORD);
        self.fx
            .storage
            .clone()
            .set_account_settings(account.id, &settings())
            .unwrap()
            .unwrap();
        account.id
    }

    fn merge(&self, cloud: Option<&Bytes>, remove: &[&str]) -> SettingsMerge {
        let query = Query::MergeSettings {
            cloud: cloud.cloned(),
            state: self.state.clone(),
            left_out: self.left_out.clone(),
            remove: remove.iter().map(|email| address(email)).collect(),
        };
        let Response::MergeSettings(merge) = self.engine.query(query).unwrap() else {
            panic!("not a merge");
        };
        merge
    }

    fn apply(&mut self, data: Bytes, add: &[&str]) -> SettingsApplied {
        let events = self.engine.subscribe();
        self.engine
            .execute(Command::ApplySettings {
                data,
                state: self.state.clone(),
                left_out: self.left_out.clone(),
                add: add.iter().map(|email| address(email)).collect(),
            })
            .unwrap();
        let applied = std::iter::from_fn(|| events.try_recv().ok())
            .find_map(|event| match event {
                Event::SettingsApplied(applied) => Some(applied),
                _ => None,
            })
            .unwrap();
        self.state = Some(applied.state.clone());
        applied
    }

    /// A whole round.
    fn sync(&mut self, cloud: &mut Option<Bytes>) -> SettingsMerge {
        let merge = self.merge(cloud.as_ref(), &[]);
        self.left_out.extend(merge.withdrawn.iter().cloned());
        *cloud = Some(merge.data.clone());
        self.apply(merge.data.clone(), &[]);
        merge
    }

    fn edited(&self) -> bool {
        let query = Query::SettingsEdited {
            state: self.state.clone(),
            left_out: self.left_out.clone(),
        };
        let Response::SettingsEdited(edited) = self.engine.query(query).unwrap() else {
            panic!("not an answer");
        };
        edited
    }

    fn account(&self, email: &str) -> AccountId {
        let accounts = self.fx.storage.accounts().unwrap();
        accounts
            .iter()
            .find(|account| account.address.as_str() == email)
            .unwrap()
            .id
    }

    fn signature(&self, email: &str) -> String {
        let identities = self
            .fx
            .storage
            .identities(Some(self.account(email)))
            .unwrap();
        identities[0].signature.clone()
    }

    fn sign(&self, email: &str, signature: &str) {
        let held = self
            .fx
            .storage
            .identities(Some(self.account(email)))
            .unwrap()
            .remove(0);
        self.engine
            .execute(Command::UpdateIdentity {
                id: held.id,
                fields: IdentityFields {
                    signature: signature.to_owned(),
                    ..super::identity_backup(&held)
                },
            })
            .unwrap();
    }

    fn add_contact(&self, name: &str) {
        self.engine
            .execute(Command::AddContact {
                fields: ContactFields {
                    name: name.to_owned(),
                    ..ContactFields::default()
                },
                account: None,
                group: None,
            })
            .unwrap();
    }

    fn contacts(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .fx
            .storage
            .contacts(&[])
            .unwrap()
            .into_iter()
            .map(|stored| stored.contact.fields.name)
            .collect();
        names.sort_unstable();
        names
    }

    fn rename_contact(&self, from: &str, to: Option<&str>) {
        let contacts = self.fx.storage.contacts(&[]).unwrap();
        let held = contacts
            .iter()
            .find(|stored| stored.contact.fields.name == from)
            .unwrap();
        let id = held.contact.id;
        self.engine
            .execute(match to {
                Some(name) => Command::UpdateContact {
                    id,
                    fields: ContactFields {
                        name: name.to_owned(),
                        ..ContactFields::default()
                    },
                },
                None => Command::RemoveContact { id },
            })
            .unwrap();
    }

    fn rules(&self) -> Vec<String> {
        let rules = self.fx.storage.local_rules(self.account(ADA)).unwrap();
        rules.rules.into_iter().map(|rule| rule.name).collect()
    }

    fn set_rules(&self, rules: Vec<Rule>) {
        self.engine
            .execute(Command::SetRules {
                account: self.account(ADA),
                rules,
            })
            .unwrap();
    }
}

fn rule(name: &str, action: RuleAction) -> Rule {
    Rule {
        id: None,
        name: name.to_owned(),
        enabled: true,
        all: true,
        conditions: vec![RuleCondition::Subject(TextMatch {
            how: MatchKind::Contains,
            value: name.to_owned(),
            negated: false,
        })],
        actions: vec![action],
        stop: false,
    }
}

fn text(cloud: &Option<Bytes>) -> String {
    String::from_utf8(cloud.as_ref().unwrap().0.clone()).unwrap()
}

fn shares(cloud: &Option<Bytes>, email: &str) -> bool {
    let items = super::read_copy(cloud.as_ref().unwrap()).unwrap();
    items.keys().any(|key| key.account == email)
}

#[test]
fn edits_and_removals_travel_both_ways_and_then_rest() {
    let mut cloud = None;
    let (mut laptop, mut desk) = (Device::with_account(ADA), Device::with_account(ADA));
    laptop.add_contact("Grace");
    laptop.sync(&mut cloud);
    assert!(!text(&cloud).contains(PASSWORD));
    desk.sync(&mut cloud);
    assert_eq!(desk.contacts(), ["Grace"]);

    laptop.sign(ADA, "from the laptop");
    laptop.rename_contact("Grace", Some("Grace Hopper"));
    assert!(laptop.edited());
    laptop.sync(&mut cloud);
    desk.sync(&mut cloud);
    assert_eq!(desk.signature(ADA), "from the laptop");
    assert_eq!(desk.contacts(), ["Grace Hopper"]);

    desk.rename_contact("Grace Hopper", None);
    desk.add_contact("Linus");
    desk.sync(&mut cloud);
    laptop.sync(&mut cloud);
    assert_eq!(laptop.contacts(), ["Linus"]);

    assert!(!laptop.sync(&mut cloud).changed);
    assert!(!desk.sync(&mut cloud).changed);
    assert!(!laptop.edited() && !desk.edited());
}

#[test]
fn joining_replaces_nothing_on_either_side() {
    let mut cloud = None;
    let (mut laptop, mut desk) = (Device::with_account(ADA), Device::with_account(ADA));
    laptop.sign(ADA, "laptop");
    desk.sign(ADA, "desk");
    laptop.sync(&mut cloud);
    desk.sync(&mut cloud);
    laptop.sync(&mut cloud);
    assert_eq!(laptop.signature(ADA), "laptop");
    assert_eq!(desk.signature(ADA), "desk");
    // The next edit is the newer one everywhere.
    desk.sign(ADA, "both");
    desk.sync(&mut cloud);
    laptop.sync(&mut cloud);
    assert_eq!(laptop.signature(ADA), "both");
}

#[test]
fn where_a_password_goes_is_never_changed_from_elsewhere() {
    let mut cloud = None;
    let (mut laptop, mut desk) = (Device::with_account(ADA), Device::with_account(ADA));
    laptop.sync(&mut cloud);
    desk.sync(&mut cloud);
    let mut moved = settings();
    let ServerSettings::Imap(imap) = &mut moved else {
        panic!("not IMAP");
    };
    imap.incoming.host = "elsewhere.example.org".to_owned();
    laptop
        .fx
        .storage
        .clone()
        .set_account_settings(laptop.account(ADA), &moved)
        .unwrap();
    laptop.sync(&mut cloud);
    assert!(text(&cloud).contains("elsewhere.example.org"));
    desk.sync(&mut cloud);
    let held = desk.fx.storage.accounts().unwrap()[0].settings.clone();
    assert_eq!(held, Some(settings()));
    // Nor does the desk's own put the old one back into the copy.
    assert!(!desk.sync(&mut cloud).changed);
    assert!(text(&cloud).contains("elsewhere.example.org"));
}

#[test]
fn accounts_come_on_request_and_leave_the_copy_but_no_device() {
    let mut cloud = None;
    let (mut laptop, mut desk) = (Device::with_account(ADA), Device::with_account(BOB));
    laptop.sign(ADA, "Ada");
    laptop.sync(&mut cloud);
    let merge = desk.sync(&mut cloud);
    assert_eq!(merge.offered, [address(ADA)]);
    assert_eq!(desk.fx.storage.accounts().unwrap().len(), 1);

    let applied = desk.apply(cloud.clone().unwrap(), &[ADA]);
    assert!(!applied.unfinished);
    assert_eq!(desk.signature(ADA), "Ada");
    let added = desk.account(ADA);
    let accounts = desk.fx.storage.accounts().unwrap();
    let added = accounts.iter().find(|account| account.id == added).unwrap();
    assert_eq!(added.settings, Some(settings()));
    desk.sync(&mut cloud);
    assert_eq!(desk.merge(cloud.as_ref(), &[]).offered, []);

    // The laptop stops sharing Ada: the copy forgets her, the desk keeps her.
    laptop.left_out.push(address(ADA));
    let merge = laptop.merge(cloud.as_ref(), &[ADA]);
    assert!(merge.changed);
    cloud = Some(merge.data.clone());
    laptop.apply(merge.data, &[]);
    assert!(!shares(&cloud, ADA));
    let merge = desk.sync(&mut cloud);
    assert_eq!(merge.withdrawn, [address(ADA)]);
    assert!(!shares(&cloud, ADA));
    assert_eq!(desk.signature(ADA), "Ada");
    assert!(!desk.sync(&mut cloud).changed);

    // An account removed from a device stays in the copy.
    let bob = desk.account(BOB);
    desk.engine
        .execute(Command::RemoveAccount { id: bob })
        .unwrap();
    let merge = desk.sync(&mut cloud);
    assert_eq!(merge.offered, [address(BOB)]);
}

#[test]
fn an_account_made_anew_does_not_reset_the_copy() {
    let mut cloud = None;
    let mut laptop = Device::with_account(ADA);
    laptop.sign(ADA, "kept");
    laptop.sync(&mut cloud);
    let id = laptop.account(ADA);
    laptop
        .engine
        .execute(Command::RemoveAccount { id })
        .unwrap();
    laptop.add_account(ADA);
    laptop.sync(&mut cloud);
    assert!(text(&cloud).contains("kept"));
}

#[test]
fn rules_that_send_mail_stay_on_their_device_and_others_wait_for_folders() {
    let mut cloud = None;
    let (mut laptop, mut desk) = (Device::with_account(ADA), Device::with_account(ADA));
    let archive =
        laptop
            .fx
            .storage
            .seed_mailbox(laptop.account(ADA), "Archive", MailboxRole::Archive, 1);
    laptop.set_rules(vec![
        rule("forward", RuleAction::Forward(address(BOB))),
        rule("file", RuleAction::MoveTo(archive)),
    ]);
    laptop.sync(&mut cloud);
    assert!(!text(&cloud).contains("forward"));

    let applied = desk.apply(cloud.clone().unwrap(), &[]);
    assert!(applied.unfinished);
    assert!(desk.rules().is_empty());
    desk.fx
        .storage
        .seed_mailbox(desk.account(ADA), "Archive", MailboxRole::Archive, 1);
    desk.sync(&mut cloud);
    assert_eq!(desk.rules(), ["file"]);

    desk.set_rules(vec![rule("read", RuleAction::MarkRead)]);
    desk.sync(&mut cloud);
    laptop.sync(&mut cloud);
    assert_eq!(laptop.rules(), ["forward", "read"]);
}

#[test]
fn an_edit_made_while_the_copy_is_written_is_shared_next() {
    let mut cloud = None;
    let mut laptop = Device::with_account(ADA);
    laptop.sync(&mut cloud);
    laptop.sign(ADA, "first");
    let merge = laptop.merge(cloud.as_ref(), &[]);
    laptop.sign(ADA, "second");
    laptop.add_contact("Grace");
    let applied = laptop.apply(merge.data.clone(), &[]);
    assert!(applied.unfinished);
    assert_eq!(laptop.signature(ADA), "second");
    cloud = Some(merge.data);
    laptop.sync(&mut cloud);
    assert!(text(&cloud).contains("second") && text(&cloud).contains("Grace"));
}

#[test]
fn a_renamed_tag_is_not_taken_off_mail_elsewhere() {
    let mut cloud = None;
    let (mut laptop, mut desk) = (Device::new(), Device::new());
    let add = |name: &str| Command::AddTag {
        name: name.to_owned(),
        color: KeywordHue::Blue,
    };
    laptop.engine.execute(add("Work")).unwrap();
    laptop.sync(&mut cloud);
    desk.sync(&mut cloud);
    let id = laptop.fx.storage.tags().unwrap()[0].id;
    laptop.engine.execute(Command::RemoveTag { id }).unwrap();
    laptop.sync(&mut cloud);
    desk.sync(&mut cloud);
    assert_eq!(desk.fx.storage.tags().unwrap().len(), 1);
    assert!(!desk.sync(&mut cloud).changed);
    assert!(!laptop.sync(&mut cloud).changed);
}

#[test]
fn what_a_newer_version_shares_passes_through() {
    let mut laptop = Device::with_account(ADA);
    let mut cloud = None;
    laptop.sync(&mut cloud);
    let mut copy: serde_json::Value = serde_json::from_str(&text(&cloud)).unwrap();
    copy["items"]
        .as_array_mut()
        .unwrap()
        .push(serde_json::json!({
            "kind": "from_the_future", "account": "", "name": "x", "value": {"deep": [1]}
        }));
    cloud = Some(Bytes(serde_json::to_vec(&copy).unwrap()));
    laptop.sign(ADA, "edited");
    laptop.sync(&mut cloud);
    assert!(text(&cloud).contains("from_the_future") && text(&cloud).contains("edited"));

    copy["format"] = serde_json::json!(99);
    let refused = laptop.engine.query(Query::MergeSettings {
        cloud: Some(Bytes(serde_json::to_vec(&copy).unwrap())),
        state: None,
        left_out: Vec::new(),
        remove: Vec::new(),
    });
    assert!(refused.is_err());
}
