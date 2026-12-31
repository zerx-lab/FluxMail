use std::collections::BTreeMap;

use fluxmail_proto::{
    ComposeId, ContactMergeField as Field, ContactMergeReview, ContactMergeSelection,
    ContactMergeSource, ContactScope, Correspondent, MergeRequest, MergeRow, TemplateDraft,
    TemplateRequest,
};

use super::*;

fn source(rig: &Rig) -> ContactMergeSource {
    let identity = rig
        .engine
        .identities()
        .unwrap()
        .into_iter()
        .find(|identity| identity.account == rig.account)
        .unwrap();
    ContactMergeSource {
        account: rig.account,
        identity: identity.id,
        sender: identity.address.to_string(),
        scope: ContactScope::Team {
            book: "local".into(),
            organization: Some("Acme".into()),
            department: Some("Lab".into()),
            title: "engineer".into(),
        },
    }
}

fn employee(number: i64, name: &str, email: &str) -> StoredContact {
    let mut person = stored(number, name, email, false, 0, None);
    person.contact.fields.organization = "Acme".into();
    person.contact.fields.department = Some("Lab".into());
    person.contact.fields.title = "Staff Engineer".into();
    person.contact.fields.notes = "Personal note".into();
    person
}

fn list(rig: &Rig, source: &ContactMergeSource) -> ContactMergeReview {
    let Response::ContactMergeReview(review) = rig
        .engine
        .query(Query::ContactMergeReview {
            source: source.clone(),
        })
        .unwrap()
    else {
        panic!("expected contact merge recipients")
    };
    review
}

fn attempt(rig: &Rig, source: &ContactMergeSource) -> (MergeRequest, ContactMergeSelection) {
    let review = list(rig, source);
    let old = Correspondent {
        name: None,
        address: "template@example.org".into(),
    };
    let draft = TemplateDraft {
        identity: None,
        to: vec![old.clone()],
        cc: vec![old.clone()],
        bcc: vec![old],
        subject: "Hello {{name}} in {{unit}}".into(),
        text: Some("For {{mail}}".into()),
        html: None,
        attachments: vec![],
    };
    let template = rig
        .fx
        .storage
        .clone()
        .insert_template("Updates", &draft)
        .unwrap();
    let columns = BTreeMap::from([
        ("name".to_owned(), Field::Name),
        ("unit".to_owned(), Field::Department),
        ("mail".to_owned(), Field::Email),
    ]);
    let mut rows = Vec::new();
    let mut ids = Vec::new();
    for person in &review.people {
        let address = person.emails.last().unwrap().address.clone();
        let values = columns
            .iter()
            .map(|(name, field)| (name.clone(), field.value(person, &address).to_owned()))
            .collect();
        ids.push(person.id);
        rows.push(MergeRow {
            personal_file: None,
            to: Correspondent {
                name: Some(person.name.clone()),
                address,
            },
            values,
        });
    }
    (
        MergeRequest {
            template: template.id,
            expected_template: None,
            checked_attachments: Vec::new(),
            account: source.account,
            identity: Some(source.identity),
            expected_sender: Some(source.sender.clone()),
            expected_mailbox: None,
            compose: ComposeId(600),
            rows,
        },
        ContactMergeSelection {
            scope: source.scope.clone(),
            expected: review.version,
            ids,
            columns,
            subject: draft.subject,
            text: draft.text,
            html: draft.html,
        },
    )
}

fn queue(rig: &Rig, request: MergeRequest, selection: ContactMergeSelection) -> Result<(), Error> {
    rig.engine.execute(Command::SendContactMerge {
        request,
        selection: Box::new(selection),
        receipt: None,
    })
}

#[test]
fn contact_merge_receipt_names_the_identity_and_exact_committed_prefix() {
    let rig = rig();
    let mut storage = rig.fx.storage.clone();
    storage
        .insert_contact(&employee(1, "Ada", "ada@example.org"))
        .unwrap();
    storage
        .insert_contact(&employee(2, "Bea", "bea@example.org"))
        .unwrap();
    let source = source(&rig);
    let (request, selection) = attempt(&rig, &source);
    let receipt = Bytes(vec![3; MergeRequest::RECEIPT_BYTES]);
    storage.refuse_next_enqueue(ComposeId(601));
    assert!(
        rig.engine
            .execute(Command::SendContactMerge {
                request,
                selection: Box::new(selection),
                receipt: Some(receipt.clone()),
            })
            .is_err()
    );
    let queued = storage.outbox(None).unwrap();
    assert_eq!(queued.len(), 1);
    let item = &queued.first().unwrap().item;
    assert_eq!(item.compose, ComposeId(600));
    let reports: Vec<_> = rig
        .drain()
        .into_iter()
        .filter(|event| matches!(event, Event::MergeQueued { .. }))
        .collect();
    assert_eq!(
        reports,
        [Event::MergeQueued {
            receipt,
            account: source.account,
            identity: Some(source.identity),
            first: ComposeId(600),
            rows: 2,
            queued: vec![item.id],
        }]
    );
}

#[test]
fn contact_merge_queues_only_the_chosen_address_of_each_saved_contact_and_no_template_copies() {
    let rig = rig();
    let mut storage = rig.fx.storage.clone();
    let mut ada = employee(1, "Ada", "private@example.org");
    ada.contact.fields.emails.push(ContactEmail {
        address: "work@example.org".into(),
        label: None,
    });
    let id = storage.insert_contact(&ada).unwrap();
    storage
        .insert_contact(&employee(2, "Bea", "bea@example.org"))
        .unwrap();
    let mut collected = employee(3, "History", "history@example.org");
    collected.contact.collected = true;
    storage.insert_contact(&collected).unwrap();
    let source = source(&rig);
    let (request, selection) = attempt(&rig, &source);
    assert_eq!(request.rows.len(), 2);
    let mut changed = state_of(&rig, id).unwrap();
    changed.contact.uses = 8;
    changed.contact.last_used = Some(NOW);
    changed.contact.fields.notes = "Another personal note".into();
    storage.update_contact(&changed).unwrap();
    queue(&rig, request, selection).unwrap();
    let outbox = storage.outbox(None).unwrap();
    assert_eq!(outbox.len(), 2);
    for (entry, (name, address)) in outbox
        .iter()
        .zip([("Ada", "work@example.org"), ("Bea", "bea@example.org")])
    {
        assert_eq!(entry.envelope.recipients, [address]);
        assert!(entry.copies.is_empty());
        assert_eq!(entry.item.subject, format!("Hello {name} in Lab"));
        let raw = storage.outbox_raw(entry.item.id).unwrap().unwrap();
        let message = String::from_utf8_lossy(&raw);
        for forbidden in [
            "template@example.org",
            "private@example.org",
            "personal note",
            "Bcc:",
            "Cc:",
        ] {
            assert!(!message.contains(forbidden));
        }
    }
}

#[test]
fn contact_merge_rejects_forged_rows_changed_sender_template_fields_and_membership() {
    let rig = rig();
    let mut storage = rig.fx.storage.clone();
    let ada = storage
        .insert_contact(&employee(1, "Ada", "ada@example.org"))
        .unwrap();
    let bea = storage
        .insert_contact(&employee(2, "Bea", "bea@example.org"))
        .unwrap();
    let source = source(&rig);
    let (request, selection) = attempt(&rig, &source);
    let check = |r, s| {
        assert!(queue(&rig, r, s).is_err());
        assert!(storage.outbox(None).unwrap().is_empty());
    };
    let mut altered = request.clone();
    altered.rows.last_mut().unwrap().to.address = "other@example.org".into();
    check(altered, selection.clone());
    let mut altered = request.clone();
    altered
        .rows
        .last_mut()
        .unwrap()
        .values
        .insert("unit".into(), "Personal note".into());
    check(altered, selection.clone());
    let mut altered = request.clone();
    altered.expected_sender = Some("another@example.org".into());
    check(altered, selection.clone());
    let mut altered = selection.clone();
    altered.ids = vec![ada, ada];
    check(request.clone(), altered);
    let mut altered = selection.clone();
    altered.text = Some("Another template".into());
    check(request.clone(), altered);
    let mut altered = selection.clone();
    altered.scope = ContactScope::All;
    check(request.clone(), altered);
    let mut changed = state_of(&rig, bea).unwrap();
    changed.contact.fields.title = "Manager".into();
    storage.update_contact(&changed).unwrap();
    assert!(matches!(
        queue(&rig, request, selection),
        Err(Error::ContactMergeChanged)
    ));
    assert!(storage.outbox(None).unwrap().is_empty());
}

#[test]
fn contact_merge_counts_hidden_group_members_and_rejects_alias_collisions_and_remote_groups() {
    let rig = rig();
    let mut storage = rig.fx.storage.clone();
    storage
        .insert_contact(&employee(1, "Ada", "person@例子.com"))
        .unwrap();
    storage
        .insert_contact(&employee(2, "Bea", "PERSON@xn--fsqu00a.com"))
        .unwrap();
    let other = ContactSource {
        account: AccountId::new(999),
        addressbook: "Team".into(),
    };
    let mut foreign = employee(3, "Personal", "personal@example.org");
    foreign.contact.source = Some(other.clone());
    foreign.link = Some(crate::ContactLink {
        book: BOOK.into(),
        href: format!("{BOOK}3.vcf"),
        etag: None,
    });
    storage.insert_contact(&foreign).unwrap();
    let local = new_group(
        "group".into(),
        "Updates".into(),
        vec![
            "uid-1".into(),
            "uid-2".into(),
            "uid-3".into(),
            "missing".into(),
        ],
        None,
        NOW,
    );
    let group = storage.insert_contact(&local).unwrap();
    let mut source = source(&rig);
    source.scope = ContactScope::Group(group);
    let review = list(&rig, &source);
    assert_eq!(
        (review.people.len(), review.excluded, review.unresolved),
        (2, 1, 1)
    );
    let json = serde_json::to_string(&review).unwrap();
    assert!(!json.contains("Personal"));
    assert!(!json.contains("personal@example.org"));
    let (request, selection) = attempt(&rig, &source);
    assert!(matches!(
        queue(&rig, request.clone(), selection.clone()),
        Err(Error::ContactMergeChanged)
    ));
    let mut unique = request;
    unique.rows.truncate(1);
    let mut first = selection;
    first.ids.truncate(1);
    rig.engine
        .execute(Command::RenameContactGroup {
            id: group,
            name: "Changed".into(),
        })
        .unwrap();
    assert!(matches!(
        queue(&rig, unique, first),
        Err(Error::ContactMergeChanged)
    ));
    assert!(storage.outbox(None).unwrap().is_empty());
    let remote = new_group(
        "remote".into(),
        "Remote".into(),
        vec![],
        Some(other.clone()),
        NOW,
    );
    source.scope = ContactScope::Group(storage.insert_contact(&remote).unwrap());
    assert!(rig.engine.contact_merge_review(&source).is_err());
    source.scope = ContactScope::Team {
        book: crate::ContactCandidate::book_key(Some(&other), Some(BOOK)).unwrap(),
        organization: None,
        department: None,
        title: String::new(),
    };
    assert!(rig.engine.contact_merge_review(&source).is_err());
}

#[test]
fn contact_merge_rechecks_between_rows_before_a_delayed_sync_event_and_stops_at_the_change() {
    let rig = rig();
    let mut storage = rig.fx.storage.clone();
    let ada = storage
        .insert_contact(&employee(1, "Ada", "ada@example.org"))
        .unwrap();
    let bea = storage
        .insert_contact(&employee(2, "Bea", "bea@example.org"))
        .unwrap();
    let cal = storage
        .insert_contact(&employee(3, "Cal", "cal@example.org"))
        .unwrap();
    let source = source(&rig);
    let (request, selection) = attempt(&rig, &source);
    let template = storage.template(request.template).unwrap().unwrap();
    let check = MergeCheck::new(
        &rig.engine.shared.lock().unwrap(),
        &request,
        selection,
        &template.draft,
    )
    .unwrap();
    let rows = request
        .rows
        .into_iter()
        .zip([ada, bea, cal])
        .map(|(row, id)| {
            if id != ada {
                // Mutate under the same lock as a sync round, without announcing
                // it yet. Exchanged mail is harmless. A job transfer is not.
                let mut db = rig.engine.shared.lock().unwrap();
                let mut current = db.contact(id).unwrap().unwrap();
                current.contact.uses += 1;
                if id == cal {
                    current.contact.fields.department = Some("Accounts".into());
                }
                db.update_contact(&current).unwrap();
            }
            let mut draft = rig
                .engine
                .template_draft(&TemplateRequest {
                    expected_template: None,
                    template: request.template,
                    account: request.account,
                    compose: ComposeId(u64::try_from(id.get()).unwrap()),
                    identity: request.identity,
                    values: row.values,
                })
                .unwrap();
            draft.expected_sender.clone_from(&request.expected_sender);
            draft.to = vec![row.to];
            draft.cc.clear();
            draft.bcc.clear();
            draft
        });
    let mut ids = Vec::new();
    let outcome = rig
        .engine
        .send_all(rig.account, rows, Some(check), &mut ids);
    assert!(matches!(outcome, Err(Error::ContactMergeChanged)));
    let queued = storage.outbox(None).unwrap();
    assert_eq!(queued.len(), 2);
    assert_eq!(
        ids,
        queued.iter().map(|entry| entry.item.id).collect::<Vec<_>>()
    );
    assert!(queued.iter().all(|entry| {
        !entry
            .envelope
            .recipients
            .contains(&"cal@example.org".to_string())
    }));
}
