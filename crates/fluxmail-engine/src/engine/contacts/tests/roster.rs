use super::*;
use fluxmail_proto::{
    ContactImport, ContactRosterAction as Action, ContactRosterReview, ContactRosterRow as Row,
};

fn row(name: &str, address: &str) -> Row {
    Row {
        name: name.into(),
        address: address.into(),
        organization: "Acme".into(),
        department: "Research".into(),
        title: "Lead".into(),
    }
}

fn review(rig: &Rig, rows: &[Row]) -> ContactRosterReview {
    let Response::ContactRosterReview(review) = rig
        .engine
        .query(Query::ContactRosterReview {
            rows: rows.to_vec(),
        })
        .unwrap()
    else {
        panic!("expected a roster review")
    };
    review
}

fn commit(
    rig: &Rig,
    rows: &[Row],
    review: ContactRosterReview,
    fill_empty: bool,
) -> Result<(), Error> {
    rig.engine.execute(Command::ImportContactRoster {
        rows: rows.to_vec(),
        expected: review.version,
        fill_empty,
        replace_rows: Vec::new(),
    })
}

#[test]
fn roster_is_idempotent_and_only_saves_history_and_fills_local_gaps_by_choice() {
    let rig = rig();
    let ada = add(&rig, "Ada", "ada@example.org");
    let mut storage = rig.fx.storage.clone();
    let history = storage
        .insert_contact(&stored(8, "Bea", "bea@example.org", true, 12, Some(NOW)))
        .unwrap();
    let rows = [
        row("Ada", "ADA@EXAMPLE.ORG"),
        row("Bea", "bea@example.org"),
        row("Cal", "cal@example.org"),
    ];
    let first = review(&rig, &rows);
    assert_eq!(
        first.outcomes,
        [Action::Fill, Action::SaveHistory, Action::Add]
    );
    assert_eq!(contacts(&rig).len(), 2);
    rig.drain();
    commit(&rig, &rows, first, false).unwrap();
    assert!(
        rig.drain()
            .contains(&Event::ContactRosterImported(ContactImport {
                added: 1,
                updated: 0
            }))
    );
    assert!(state_of(&rig, history).unwrap().contact.collected);
    assert_eq!(state_of(&rig, ada.id).unwrap().contact, ada);
    let second = review(&rig, &rows);
    assert_eq!(
        second.outcomes,
        [Action::Fill, Action::SaveHistory, Action::Unchanged]
    );
    let mut current = state_of(&rig, ada.id).unwrap();
    current.contact.fields.notes = "Edited during the preview".into();
    current.contact.uses = 17;
    storage.update_contact(&current).unwrap();
    commit(&rig, &rows, second, true).unwrap();
    let saved = state_of(&rig, ada.id).unwrap().contact;
    assert_eq!(saved.fields.department.as_deref(), Some("Research"));
    assert_eq!(saved.fields.notes, current.contact.fields.notes);
    assert_eq!(saved.fields.emails, ada.fields.emails);
    assert_eq!(saved.uid, ada.uid);
    assert_eq!(saved.uses, 17);
    let saved = state_of(&rig, history).unwrap().contact;
    assert!(!saved.collected);
    assert_eq!((saved.uses, saved.last_used), (12, Some(NOW)));
    let third = review(&rig, &rows);
    assert_eq!(third.outcomes, [Action::Unchanged; 3]);
    commit(&rig, &rows, third, true).unwrap();
    assert_eq!(contacts(&rig).len(), 3);
    assert!(
        export(&rig, vec![ada.id])
            .unwrap()
            .contains("ORG:Acme;Research")
    );
}

#[test]
fn staff_moves_require_individual_approval_and_a_current_local_group_preview() {
    let rig = rig();
    let mut rows = [row("Ada", "ada@example.org"), row("Bo", "bo@example.org")];
    commit(&rig, &rows, review(&rig, &rows), false).unwrap();
    let id = contacts(&rig)
        .iter()
        .find(|card| card.fields.name == "Ada")
        .unwrap()
        .id;
    let ada = rows.first_mut().unwrap();
    ada.department = "Procurement".into();
    ada.title.clear();
    rows.last_mut().unwrap().name = "Another person".into();
    let first = review(&rig, &rows);
    assert_eq!(first.outcomes, [Action::Mismatch; 2]);
    assert_eq!(first.work_changes.len(), 1);
    assert_eq!(
        first
            .work_changes
            .get(&0)
            .map(|row| row.current.department.as_str()),
        Some("Research")
    );
    let approve = |plan: &ContactRosterReview, replace_rows| {
        rig.engine.execute(Command::ImportContactRoster {
            rows: rows.to_vec(),
            expected: plan.version.clone(),
            fill_empty: true,
            replace_rows,
        })
    };
    approve(&first, vec![]).unwrap();
    for invalid in [vec![1], vec![0, 0], vec![0, 99]] {
        assert!(matches!(
            approve(&first, invalid),
            Err(Error::ContactImportConflict)
        ));
    }
    rig.engine
        .execute(Command::AddContactGroup {
            name: "Old team".to_owned(),
            members: vec![id],
            account: None,
        })
        .unwrap();
    assert!(matches!(
        approve(&first, vec![0]),
        Err(Error::ContactImportConflict)
    ));
    let updated = review(&rig, &rows);
    assert!(
        updated
            .work_changes
            .get(&0)
            .is_some_and(|row| row.groups == ["Old team"])
    );
    let mut current = state_of(&rig, id).unwrap();
    current.contact.fields.notes = "private".into();
    rig.fx.storage.clone().update_contact(&current).unwrap();
    approve(&updated, vec![0]).unwrap();
    let fields = state_of(&rig, id).unwrap().contact.fields;
    assert_eq!(fields.department.as_deref(), Some("Procurement"));
    assert_eq!(fields.title, "Lead");
    assert_eq!(fields.notes, "private");
    assert_eq!(groups(&rig).first().unwrap().members, [id]);
    assert_eq!(
        review(&rig, &rows).outcomes,
        [Action::Unchanged, Action::Mismatch]
    );
}

#[test]
fn roster_distinguishes_aliases_idn_collisions_remote_cards_and_forgotten_people() {
    let rig = rig();
    let mut storage = rig.fx.storage.clone();
    let mut local = stored(1, "Lin", "lin@example.org", false, 0, None);
    local.contact.fields.emails.push(ContactEmail {
        address: "alias@example.org".into(),
        label: None,
    });
    let local_id = storage.insert_contact(&local).unwrap();
    let mut remote = stored(2, "Rae", "rae@example.org", false, 0, None);
    remote.contact.source = Some(ContactSource {
        account: rig.fx.account("work@example.org").id,
        addressbook: "Team".into(),
    });
    remote.state = ContactState::Created;
    let remote_id = storage.insert_contact(&remote).unwrap();
    storage
        .forget_addresses(&["forgot@xn--fsqu00a.com".into()])
        .unwrap();
    add(&rig, "Another", "shared@example.org");
    add(&rig, "One", "SHARED@example.org");
    add(&rig, "姓名", "人@例子.com");
    let rows = [
        row("Lin", "lin@example.org"),
        row("Lin", "alias@example.org"),
        row("Rae", "rae@example.org"),
        row("Private", "forgot@例子.com"),
        row("New", "new@例子.com"),
        row("New", "NEW@xn--fsqu00a.com"),
        row("One", "shared@example.org"),
        row("Different person", "人@xn--fsqu00a.com"),
        row("Bad address", "invalid..name@example.org"),
        row("Header\nInjection", "header@example.org"),
    ];
    let before = contacts(&rig);
    let plan = review(&rig, &rows);
    assert_eq!(
        plan.outcomes,
        [
            Action::Repeated,
            Action::Repeated,
            Action::Remote,
            Action::Forgotten,
            Action::Repeated,
            Action::Repeated,
            Action::Ambiguous,
            Action::Mismatch,
            Action::Invalid,
            Action::Invalid
        ]
    );
    commit(&rig, &rows, plan, true).unwrap();
    assert_eq!(contacts(&rig), before);
    assert_eq!(
        state_of(&rig, local_id).unwrap().contact.fields,
        local.contact.fields
    );
    assert_eq!(
        state_of(&rig, remote_id).unwrap().contact.fields,
        remote.contact.fields
    );
    assert_eq!(
        storage.forgotten_addresses().unwrap(),
        ["forgot@xn--fsqu00a.com"]
    );
}

#[test]
fn roster_rechecks_the_exact_input_and_local_association_before_any_write() {
    let rig = rig();
    let ada = add(&rig, "Ada", "ada@example.org");
    let rows = [row("New", "new@example.org"), row("Ada", "ada@example.org")];
    let original = review(&rig, &rows);
    let mut changed = rows.clone();
    changed.first_mut().unwrap().department = "Finance".into();
    assert!(matches!(
        commit(&rig, &changed, original.clone(), true),
        Err(Error::ContactImportConflict)
    ));
    let mut storage = rig.fx.storage.clone();
    let mut current = state_of(&rig, ada.id).unwrap();
    current.contact.fields.organization = "Elsewhere".into();
    storage.update_contact(&current).unwrap();
    assert!(matches!(
        commit(&rig, &rows, original, true),
        Err(Error::ContactImportConflict)
    ));
    assert_eq!(contacts(&rig), [current.contact]);
    assert_eq!(
        review(&rig, &rows).outcomes,
        [Action::Add, Action::Mismatch]
    );
    for rows in [
        vec![],
        vec![row("Test", "a@example.org"); Row::MAX_ROWS + 1],
    ] {
        assert!(matches!(
            rig.engine.query(Query::ContactRosterReview { rows }),
            Err(Error::InvalidContact(_))
        ));
    }
}

#[test]
fn roster_filling_keeps_what_the_address_book_does_not_show_on_a_card() {
    let rig = rig();
    // Over the size limit, so the contact has no picture while its card does.
    let photo = "A".repeat(7_000_000);
    let kept = [
        "EMAIL;TYPE=X400:c=gb ada".to_owned(),
        "TEL;TYPE=CELL:555".to_owned(),
        "TEL;TYPE=MAIN:555".to_owned(),
        format!("PHOTO:data:image/png;base64,{photo}"),
    ];
    import(
        &rig,
        &format!(
            "BEGIN:VCARD\r\nVERSION:4.0\r\nUID:urn:uuid:ada\r\nFN:Ada\r\n\
             EMAIL:ada@example.org\r\n{}\r\nEND:VCARD\r\n",
            kept.join("\r\n")
        ),
    )
    .unwrap();
    let rows = [Row {
        organization: "Acme".into(),
        ..row("Ada", "ada@example.org")
    }];
    commit(&rig, &rows, review(&rig, &rows), true).unwrap();

    let id = contacts(&rig)[0].id;
    let card = state_of(&rig, id).unwrap().vcard.unwrap();
    let card = card.replace("\r\n ", "");
    assert!(card.contains("ORG:Acme"));
    for line in kept {
        assert!(card.contains(&line), "lost {:.40}", line);
    }
}

#[test]
fn roster_aborts_insertions_if_a_later_saved_card_cannot_be_updated_safely() {
    let rig = rig();
    let mut storage = rig.fx.storage.clone();
    let mut broken = stored(1, "Ada", "ada@example.org", false, 0, None);
    broken.vcard = Some("damaged local vcard".into());
    let id = storage.insert_contact(&broken).unwrap();
    let rows = [row("New", "new@example.org"), row("Ada", "ada@example.org")];
    let plan = review(&rig, &rows);
    assert!(commit(&rig, &rows, plan, true).is_err());
    assert_eq!(contacts(&rig).len(), 1);
    assert_eq!(state_of(&rig, id).unwrap().vcard, broken.vcard);
    assert!(
        !rig.drain()
            .iter()
            .any(|event| matches!(event, Event::ContactRosterImported(_)))
    );
}
