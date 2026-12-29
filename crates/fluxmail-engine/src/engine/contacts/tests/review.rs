use super::*;
use fluxmail_proto::{ContactGroupReview, ContactScope};

fn team(book: &str) -> ContactScope {
    ContactScope::Team {
        book: book.into(),
        organization: Some("Acme".into()),
        department: Some("Research".into()),
        title: " SENIOR Scientist ".into(),
    }
}

fn employee(number: i64, name: &str, unit: &str) -> StoredContact {
    let mut person = stored(
        number,
        name,
        &format!("staff{number}@example.org"),
        false,
        1,
        None,
    );
    person.contact.fields.organization = "Acme".into();
    person.contact.fields.department = Some(unit.into());
    person.contact.fields.title = "Sénior Research Scientist".into();
    person
}

fn local_group(rig: &Rig, keys: &[&str]) -> ContactId {
    let group = new_group(
        "announcement".into(),
        "Updates".into(),
        keys.iter().map(|key| (*key).to_owned()).collect(),
        None,
        NOW,
    );
    rig.fx.storage.clone().insert_contact(&group).unwrap()
}

fn compare(rig: &Rig, id: ContactId, scope: &ContactScope) -> ContactGroupReview {
    let Response::ContactGroupReview(review) = rig
        .engine
        .query(Query::ContactGroupReview {
            id,
            scope: scope.clone(),
        })
        .unwrap()
    else {
        panic!("expected a group review")
    };
    review
}

fn apply(
    rig: &Rig,
    id: ContactId,
    scope: &ContactScope,
    review: &ContactGroupReview,
    add: Vec<ContactId>,
    remove: Vec<ContactId>,
) -> Result<(), Error> {
    rig.engine.execute(Command::ApplyContactGroupReview {
        id,
        scope: scope.clone(),
        expected: review.version.clone(),
        add,
        remove,
    })
}

fn ids(rows: &[ContactSummary]) -> Vec<ContactId> {
    rows.iter().map(|row| row.id).collect()
}

#[test]
fn group_review_changes_only_checked_members_and_keeps_unresolved_keys_and_contacts() {
    let rig = rig();
    let mut storage = rig.fx.storage.clone();
    let mut person = employee(1, "Ada", "Research");
    person.contact.fields.emails.push(ContactEmail {
        address: "alias@example.org".into(),
        label: None,
    });
    let ada = storage.insert_contact(&person).unwrap();
    let bea = storage
        .insert_contact(&employee(2, "Bea", "Research"))
        .unwrap();
    let cal = storage
        .insert_contact(&employee(3, "Cal", "Sales"))
        .unwrap();
    let dot = storage
        .insert_contact(&employee(4, "Dot", "Field"))
        .unwrap();
    let eve = storage
        .insert_contact(&employee(5, "Eve", "Research"))
        .unwrap();
    let mut seen = employee(6, "From mail", "Research");
    seen.contact.collected = true;
    storage.insert_contact(&seen).unwrap();
    let group = local_group(&rig, &["uid-2", "uid-3", "uid-4", "missing"]);
    let scope = team("local");
    let review = compare(&rig, group, &scope);
    assert_eq!(ids(&review.additions), [ada, eve]);
    assert_eq!(ids(&review.outside), [cal, dot]);
    assert_eq!(ids(&review.included), [bea]);
    assert_eq!(review.unresolved, 1);
    let before = contacts(&rig);
    rig.drain();
    apply(&rig, group, &scope, &review, vec![ada], vec![cal]).unwrap();
    assert_eq!(rig.drain(), [Event::ContactsChanged]);
    assert_eq!(contacts(&rig), before);
    assert_eq!(groups(&rig).remove(0).members, [ada, bea, dot]);
    let card = export(&rig, vec![group]).unwrap();
    assert!(card.contains("MEMBER:urn:uuid:missing"));
    assert!(card.contains("MEMBER:urn:uuid:uid-1"));
    assert!(!card.contains("MEMBER:urn:uuid:uid-3"));
    assert!(apply(&rig, group, &scope, &review, vec![eve], vec![dot]).is_err());
    let next = compare(&rig, group, &scope);
    assert_eq!(ids(&next.additions), [eve]);
    assert_eq!(ids(&next.outside), [dot]);
}

#[test]
fn group_review_separates_identical_book_names_and_protects_duplicate_uids_and_remote_groups() {
    let rig = rig();
    let mut storage = rig.fx.storage.clone();
    let source = ContactSource {
        account: rig.account,
        addressbook: "People".into(),
    };
    let remote = |number: i64, name: &str, path: &str| {
        let mut card = employee(number, name, "Research");
        card.contact.source = Some(source.clone());
        card.link = Some(crate::ContactLink {
            book: path.into(),
            href: format!("{path}{number}.vcf"),
            etag: None,
        });
        card
    };
    let here = storage.insert_contact(&remote(1, "Ada", BOOK)).unwrap();
    let there = storage
        .insert_contact(&remote(2, "Ada", "/private/"))
        .unwrap();
    let duplicate = storage.insert_contact(&remote(3, "Bea", BOOK)).unwrap();
    storage
        .insert_contact(&remote(3, "Bea", "/private/"))
        .unwrap();
    storage
        .insert_contact(&employee(4, "Cal", "Research"))
        .unwrap();
    let group = local_group(&rig, &["uid-2", "uid-3", "uid-4"]);
    let key = crate::ContactCandidate::book_key(Some(&source), Some(BOOK)).unwrap();
    let scope = team(&key);
    let review = compare(&rig, group, &scope);
    assert_eq!(ids(&review.additions), [here]);
    assert!(review.outside.is_empty());
    assert_eq!(
        (review.other_books, review.unresolved, review.ambiguous),
        (2, 1, 1)
    );
    assert!(!serde_json::to_string(&review).unwrap().contains("/dav/"));
    for (add, remove) in [
        (vec![here], vec![there]),
        (vec![duplicate], vec![]),
        (vec![here, here], vec![]),
        (vec![], vec![here]),
    ] {
        assert!(apply(&rig, group, &scope, &review, add, remove).is_err());
        assert_eq!(compare(&rig, group, &scope), review);
    }
    apply(&rig, group, &scope, &review, vec![here], vec![]).unwrap();
    let card = export(&rig, vec![group]).unwrap();
    for uid in ["uid-1", "uid-2", "uid-3", "uid-4"] {
        assert!(card.contains(&format!("MEMBER:urn:uuid:{uid}")));
    }
    let synced = new_group("remote".into(), "Updates".into(), vec![], Some(source), NOW);
    let id = storage.insert_contact(&synced).unwrap();
    assert!(
        rig.engine
            .query(Query::ContactGroupReview {
                id,
                scope: scope.clone()
            })
            .is_err()
    );
    assert!(apply(&rig, id, &scope, &review, vec![here], vec![]).is_err());
    assert_eq!(state_of(&rig, id).unwrap().members, Some(vec![]));
}

#[test]
fn group_review_rechecks_the_whole_team_group_and_scope_but_ignores_mail_usage() {
    let rig = rig();
    let mut storage = rig.fx.storage.clone();
    let ada = storage
        .insert_contact(&employee(1, "Ada", "Research"))
        .unwrap();
    let bea = storage
        .insert_contact(&employee(2, "Bea", "Sales"))
        .unwrap();
    let group = local_group(&rig, &["uid-2"]);
    let scope = team("local");
    let first = compare(&rig, group, &scope);
    let save = |review| apply(&rig, group, &scope, review, vec![ada], vec![bea]);
    let mut changed_scope = scope.clone();
    if let ContactScope::Team { title, .. } = &mut changed_scope {
        title.clear();
    }
    assert!(apply(&rig, group, &changed_scope, &first, vec![ada], vec![]).is_err());
    assert!(
        rig.engine
            .query(Query::ContactGroupReview {
                id: group,
                scope: ContactScope::All
            })
            .is_err()
    );
    let newcomer = storage
        .insert_contact(&employee(3, "Newcomer", "Research"))
        .unwrap();
    assert!(save(&first).is_err());
    let second = compare(&rig, group, &scope);
    let mut changed = state_of(&rig, newcomer).unwrap();
    changed.contact.fields.emails.clear();
    storage.update_contact(&changed).unwrap();
    assert!(save(&second).is_err());
    let third = compare(&rig, group, &scope);
    rig.engine
        .execute(Command::RenameContactGroup {
            id: group,
            name: "Changed".into(),
        })
        .unwrap();
    assert!(save(&third).is_err());
    assert_eq!(groups(&rig).remove(0).members, [bea]);
    let fourth = compare(&rig, group, &scope);
    changed.contact.uses = 18;
    changed.contact.last_used = Some(NOW);
    storage.update_contact(&changed).unwrap();
    save(&fourth).unwrap();
    assert_eq!(groups(&rig).remove(0).members, [ada]);
    storage.delete_contact(newcomer).unwrap();
    let mut moved = state_of(&rig, ada).unwrap();
    moved.contact.fields.department = Some("Field".into());
    storage.update_contact(&moved).unwrap();
    let empty = compare(&rig, group, &scope);
    assert!(!empty.has_team());
    assert!(apply(&rig, group, &scope, &empty, vec![], vec![ada]).is_err());
    assert_eq!(groups(&rig).remove(0).members, [ada]);
}
