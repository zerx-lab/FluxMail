use super::*;

const TEAM: &str = "role:button[Acme · Research]";
const NEXT: &str = "role:button[Review changes (1)]";
const UPDATE: &str = "role:button[Update group]";
const OUTSIDE: &str = "role:radio[Outside · 2]";
const ORIGINAL: [&str; 4] = ["saved-0", "saved-2", "saved-3", "missing"];

fn prepare(dir: &Path, phone: bool) -> Headless {
    colleagues(dir);
    let mut db = database(dir);
    db.insert_contact(&StoredContact {
        contact: Contact {
            id: ContactId::new(0),
            fields: ContactFields {
                name: "Updates".into(),
                ..Default::default()
            },
            uid: "local-updates".into(),
            collected: false,
            uses: 0,
            last_used: None,
            source: None,
        },
        members: Some(ORIGINAL.iter().map(|key| (*key).to_owned()).collect()),
        link: None,
        vcard: None,
        state: ContactState::Clean,
    })
    .unwrap();
    drop(db);
    let mut app = open(dir, phone);
    if phone {
        app.wait_for("role:button[Ada ada@example.org]").unwrap();
        app.press("role:button[Address books]").unwrap();
        app.wait_for("role:menuitemradio[Updates]").unwrap();
        app.press("role:menuitemradio[Updates]").unwrap();
    } else {
        let group = "id:pane-sidebar >> role:button[Updates]";
        app.wait_for(group).unwrap();
        app.press(group).unwrap();
    }
    app.wait_for_gone("role:button[Bea bea@example.org]", GONE)
        .unwrap();
    app.press("role:button[More contact actions]").unwrap();
    app.press("role:menuitem[Compare with a team…]").unwrap();
    app.wait_for(TEAM).unwrap();
    app.press(TEAM).unwrap();
    app.wait_for(OUTSIDE).unwrap();
    app
}

fn members(dir: &Path) -> Vec<String> {
    let groups = database(dir).contact_groups().unwrap();
    assert_eq!(groups.len(), 1);
    let group = groups.first().unwrap();
    assert!(group.contact.source.is_none());
    group.members.clone().unwrap()
}

#[test]
fn group_review_checks_additions_and_each_removal_then_keeps_unchecked_members() {
    let dir = tempdir().unwrap();
    let mut app = prepare(dir.path(), false);
    app.wait_for("Local group · Updates").unwrap();
    assert!(
        !app.screen()
            .enabled("role:button[Review changes (0)]")
            .unwrap()
    );
    app.press("role:button[Select all to add]").unwrap();
    app.wait_for(NEXT).unwrap();
    app.press("role:radio[In both · 1]").unwrap();
    app.wait_for("These people already belong to this group and match your filter.")
        .unwrap();
    app.press(OUTSIDE).unwrap();
    app.wait_for("role:checkbox[Cal cal@example.org]").unwrap();
    assert!(
        !app.screen()
            .matches("role:button[Select all to add]")
            .unwrap()
    );
    app.press("role:checkbox[Cal cal@example.org]").unwrap();
    let two = "role:button[Review changes (2)]";
    app.wait_for(two).unwrap();
    app.press(two).unwrap();
    app.wait_for("Add 1 · Remove 1").unwrap();
    app.wait_for("Remove from group").unwrap();
    app.press_key("escape").unwrap();
    app.wait_for(two).unwrap();
    app.press(two).unwrap();
    app.wait_for(UPDATE).unwrap();
    app.press(UPDATE).unwrap();
    app.wait_for_gone(UPDATE, GONE).unwrap();
    app.wait_for("role:button[Bea bea@example.org]").unwrap();
    app.wait_for_gone("role:button[Cal cal@example.org]", GONE)
        .unwrap();
    drop(app);
    assert_eq!(
        members(dir.path()),
        ["saved-0", "saved-3", "missing", "saved-1"]
    );
    assert_eq!(database(dir.path()).contacts(&[]).unwrap().len(), 4);
}

#[test]
fn group_review_phone_can_cancel_and_add_without_removing_any_outside_members() {
    let dir = tempdir().unwrap();
    let mut app = prepare(dir.path(), true);
    let bea = "role:checkbox[Bea bea@example.org]";
    app.wait_for(bea).unwrap();
    app.press(bea).unwrap();
    app.press(NEXT).unwrap();
    app.wait_for("Add 1 · Remove 0").unwrap();
    app.back().unwrap();
    app.wait_for(NEXT).unwrap();
    app.back().unwrap();
    app.wait_for(TEAM).unwrap();
    app.back().unwrap();
    app.wait_for_gone(TEAM, GONE).unwrap();
    assert_eq!(members(dir.path()), ORIGINAL);
    app.press("role:button[More contact actions]").unwrap();
    app.press("role:menuitem[Compare with a team…]").unwrap();
    app.wait_for(TEAM).unwrap();
    app.press(TEAM).unwrap();
    app.wait_for(bea).unwrap();
    assert!(
        !app.screen()
            .enabled("role:button[Review changes (0)]")
            .unwrap()
    );
    app.press(bea).unwrap();
    app.press(NEXT).unwrap();
    app.wait_for(UPDATE).unwrap();
    app.press(UPDATE).unwrap();
    app.wait_for_gone(UPDATE, GONE).unwrap();
    app.wait_for("role:button[Bea bea@example.org]").unwrap();
    drop(app);
    assert_eq!(
        members(dir.path()),
        ["saved-0", "saved-2", "saved-3", "missing", "saved-1"]
    );
}

#[test]
fn group_review_stops_on_a_job_transfer_and_resets_the_selection() {
    let dir = tempdir().unwrap();
    let mut app = prepare(dir.path(), false);
    app.press("role:button[Select all to add]").unwrap();
    app.press(NEXT).unwrap();
    app.wait_for(UPDATE).unwrap();
    let mut db = database(dir.path());
    let mut bea = db.contacts(&["bea".into()]).unwrap().pop().unwrap();
    bea.contact.fields.department = Some("Accounts".into());
    assert!(db.update_contact(&bea).unwrap());
    app.press(UPDATE).unwrap();
    app.wait_for("The group or directory changed. Nothing was saved. Choose the team again.")
        .unwrap();
    app.wait_for(TEAM).unwrap();
    app.press(TEAM).unwrap();
    app.wait_for("role:radio[To add · 0]").unwrap();
    assert!(
        !app.screen()
            .enabled("role:button[Review changes (0)]")
            .unwrap()
    );
    drop(app);
    assert_eq!(members(dir.path()), ORIGINAL);
}
