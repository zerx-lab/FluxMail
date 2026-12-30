use super::*;
use crate::ui;

fn group(id: i64, names: &[&str]) -> Group {
    let files: Rc<[Attachment]> = names
        .iter()
        .enumerate()
        .map(|(index, name)| Attachment {
            name: Some((*name).to_owned()),
            part: PartId(index.to_string()),
            mime_type: "application/octet-stream".to_owned(),
            size: 100,
            location: Default::default(),
            content_id: None,
            inline: false,
        })
        .collect();
    Group {
        id: MessageId::new(id),
        generation: 1,
        matched: files.iter().map(|f| f.part.clone()).collect(),
        retained: HashSet::new(),
        files,
        subject: "Purchase".into(),
        person: "张三".into(),
        sent: id == 2,
        date: id,
        rows: Vec::new(),
        end: 0,
    }
}

#[test]
fn filtered_siblings_never_silently_join_a_save() {
    let mut group = group(9, &["contract.pdf", "报价.xlsx", "terms.docx", "报价.png"]);
    let id = group.id;
    group.matched = HashSet::from([PartId("1".into())]);
    let mut display = Display {
        total: 1,
        revision: Some(1),
        ..Display::default()
    };
    display.append([group]);
    assert!(matches!(
        display.get(0).unwrap().line,
        Line::File { nested: false, .. }
    ));
    assert!(matches!(
        display.get(1).unwrap().line,
        Line::More {
            count: 3,
            related: true
        }
    ));
    display.select_all_loaded();
    assert!(display.all());
    // The files the search left out are not selected with the others.
    assert!(!display.get(1).unwrap().selected);
    assert_eq!(
        display
            .group(id)
            .unwrap()
            .targets(display.choices.expanded(id))
            .map(|a| a.name.as_deref())
            .collect::<Vec<_>>(),
        [Some("报价.xlsx")]
    );
    display.expand(id);
    assert_eq!(
        (
            display.total,
            display.len(),
            display.choices.selection.count
        ),
        (1, 5, 1)
    );
    assert!(!display.all());
    assert!(display.get(0).unwrap().partial);
    assert_eq!(
        display
            .group(id)
            .unwrap()
            .targets(true)
            .filter(|f| display
                .choices
                .selection
                .parts(id, 1)
                .unwrap()
                .contains_key(&f.part))
            .map(|a| a.name.as_deref())
            .collect::<Vec<_>>(),
        [Some("报价.xlsx")]
    );
    display.select_all_loaded();
    assert!(display.all());
    assert_eq!(display.choices.selection.count, 4);
}

#[test]
fn selection_totals_follow_offpage_retention_and_ignore_replaced_sources() {
    let mut first = group(1, &["a.pdf"]);
    let part = PartId("0".into());
    first.retained.insert(part.clone());
    let mut display = Display {
        total: 2,
        revision: Some(1),
        ..Display::default()
    };
    display.append([first.clone(), group(2, &["b.pdf"])]);
    display.select_all_loaded();
    assert_eq!(display.selected_bytes(), 200);
    assert!(!display.all_retained());

    display.next = Some(1);
    display.replace(vec![first]);
    let mut source = AttachmentRef {
        message: MessageId::new(2),
        generation: 2,
        part,
    };
    display.set_retained(&source, true);
    assert!(!display.all_retained());
    source.generation = 1;
    display.set_retained(&source, true);
    display.set_retained(&source, true);
    assert!(display.all_retained());
    assert_eq!(display.selected_bytes(), 200);
    display.remove(&[source.message]);
    assert_eq!(display.selected_bytes(), 100);
    assert!(display.all_retained());

    source.message = MessageId::new(1);
    display.set_retained(&source, false);
    assert!(!display.all_retained());
    assert!(matches!(
        display.get(0).unwrap().line,
        Line::File {
            retained: false,
            ..
        }
    ));
    display.select(source.message, None);
    assert_eq!(display.selected_bytes(), 0);
    assert!(!display.all_retained());
}

#[test]
fn folding_a_group_shifts_following_rows_without_conflating_equal_parts() {
    let bundle = group(2, &["report.pdf", "table.xlsx", "cover.png", "notes.txt"]);
    let single = group(1, &["report.pdf"]);
    let id = bundle.id;
    let mut display = Display {
        total: 5,
        revision: Some(1),
        ..Display::default()
    };
    display.append([bundle]);
    display.select(id, None);
    display.append([single]);
    assert_eq!(display.choices.selection.count, 4);
    assert!(matches!(
        display.get(4).unwrap().line,
        Line::More {
            count: 1,
            related: false
        }
    ));
    // The files behind "Show more" are part of the selection, or not.
    assert!(display.get(4).unwrap().selected);
    display.select(id, Some(&PartId("3".to_owned())));
    assert!(!display.get(4).unwrap().selected);
    display.select(id, Some(&PartId("3".to_owned())));
    display.select(id, Some(&PartId("0".to_owned())));
    assert!(display.get(4).unwrap().selected);
    display.select(id, Some(&PartId("0".to_owned())));
    assert!(!display.get(5).unwrap().selected);
    display.toggle(id);
    assert_eq!(display.len(), 2);
    assert_eq!(display.get(1).unwrap().id, MessageId::new(1));
    assert!(display.get(2).is_none());
    assert!(display.get(0).unwrap().selected);
    display.select(id, Some(&PartId("0".to_owned())));
    assert_eq!(display.choices.selection.count, 3);
    assert!(display.get(0).unwrap().partial);
    display.select_all_loaded();
    assert_eq!(display.choices.selection.count, 5);
    display.toggle(id);
    display.expand(id);
    assert_eq!(display.len(), 6);
    assert!(display.get(4).unwrap().selected);
    assert_eq!(display.get(5).unwrap().id, MessageId::new(1));
}

#[test]
fn deletion_drops_unloaded_selections_and_invalidates_the_page_offset() {
    let mut display = Display {
        total: 4,
        next: Some(2),
        revision: Some(7),
        ..Display::default()
    };
    display.append([group(1, &["one", "two"]), group(2, &["three"])]);
    display.expand(MessageId::new(1));
    display.select(MessageId::new(1), None);
    display.select(MessageId::new(2), None);
    display
        .choices
        .selection
        .insert(MessageId::new(3), 1, PartId("0".into()), 100, false);
    display.remove(&[MessageId::new(1), MessageId::new(3)]);
    assert_eq!(display.choices.selection.count, 1);
    assert_eq!(display.len(), 1);
    assert_eq!(display.get(0).unwrap().id, MessageId::new(2));
    assert!(display.get(0).unwrap().selected);
    assert!(!display.choices.expanded(MessageId::new(1)));
    assert_eq!((display.next, display.revision), (None, None));
    display.select(MessageId::new(2), None);
    display.select_all_loaded();
    assert_eq!(display.choices.selection.count, 0);
}

#[test]
fn a_replaced_message_cannot_reuse_the_selection_of_the_same_part() {
    let mut display = Display::default();
    let original = group(1, &["old.pdf"]);
    let id = original.id;
    display.append([original]);
    display.select(id, None);
    let mut replacement = group(1, &["new.pdf"]);
    replacement.generation = 2;
    assert!(display.choices.selection.parts(id, 2).is_none());
    display.replace(vec![replacement]);
    assert_eq!(display.choices.selection.count, 0);
    assert!(!display.get(0).unwrap().selected);
    display.select(id, None);
    assert!(display.choices.selection.parts(id, 1).is_none());
    assert!(display.choices.selection.parts(id, 2).is_some());
}

#[test]
fn an_offpage_snooze_cannot_mask_a_deselected_visible_file() {
    let mut display = Display {
        total: 52,
        revision: Some(1),
        ..Display::default()
    };
    display.append((1..=52).map(|i| group(i, &["hit.pdf"])));
    display.select_all_loaded();
    display.next = Some(50);
    display.revision = Some(2);
    display.total = 51;
    display.replace((1..=50).map(|i| group(i, &["hit.pdf"])).collect());
    display.select(MessageId::new(1), None);
    assert_eq!(display.choices.selection.count, display.total);
    assert!(!display.all());

    display.next = None;
    display.append([group(51, &["hit.pdf"])]);
    assert_eq!(display.choices.selection.count, 50);
    display.select_all_loaded();
    assert!(display.all());
    assert!(display.get(0).unwrap().selected);
}

#[test]
fn an_export_prunes_missing_offpage_parts_but_keeps_disclosed_siblings() {
    let mut display = Display {
        total: 53,
        revision: Some(1),
        ..Display::default()
    };
    let mut sibling = group(52, &["hit.pdf", "related.png"]);
    let id = sibling.id;
    sibling.matched.remove(&PartId("1".into()));
    display.append((1..=51).map(|i| group(i, &["hit.pdf"])));
    display.append([sibling, group(53, &["snoozed.pdf"])]);
    display.expand(id);
    display.select_all_loaded();
    assert_eq!(display.choices.selection.count, 54);

    display.next = Some(50);
    display.revision = Some(2);
    display.total = 52;
    display.replace((1..=50).map(|i| group(i, &["hit.pdf"])).collect());
    let mut gone = Selection::default();
    gone.insert(MessageId::new(53), 1, PartId("0".into()), 100, false);
    // Another source of the same message is not what went missing.
    gone.insert(MessageId::new(51), 9, PartId("0".into()), 100, false);
    display.forget(2, &gone);
    assert!(display.all());
    assert_eq!(display.choices.selection.count, 53);
    assert_eq!(display.selected_bytes(), 5300);
    assert!(
        display
            .choices
            .selection
            .parts(MessageId::new(53), 1)
            .is_none()
    );
    assert!(display.choices.expanded(id));
    assert!(
        display
            .choices
            .selection
            .parts(id, 1)
            .unwrap()
            .contains_key(&PartId("1".into()))
    );
}

#[test]
fn refreshed_groups_reconcile_changed_parts_and_removed_messages() {
    let mut display = Display {
        total: 4,
        revision: Some(1),
        ..Display::default()
    };
    display.append([
        group(1, &["one", "two"]),
        group(2, &["three"]),
        group(3, &["four"]),
    ]);
    display.select_all_loaded();
    display.total = 2;
    display.replace(vec![group(3, &["four"]), group(1, &["one"])]);
    assert!(display.all());
    assert_eq!(display.choices.selection.count, 2);
    assert_eq!(display.get(0).unwrap().id, MessageId::new(3));
    assert!(display.get(1).unwrap().selected);
    assert!(
        !display
            .choices
            .selection
            .parts(MessageId::new(1), 1)
            .unwrap()
            .contains_key(&PartId("1".into()))
    );
}

#[test]
fn showing_more_names_the_first_new_file_and_finds_every_row_again() {
    let mut bundle = group(2, &["cover.png", "a.pdf", "b.pdf", "c.pdf", "d.pdf"]);
    let id = bundle.id;
    // The search hides the first file, folding hides the last one.
    bundle.matched.remove(&PartId("0".into()));
    let mut display = Display::default();
    display.append([group(1, &["one.pdf"]), bundle]);
    assert_eq!(display.expand(id), Some(PartId("0".into())));
    assert_eq!(display.expand(id), None);
    for index in 0..display.len() {
        let place = display.get(index).unwrap().place();
        assert_eq!(display.position(&place), Some(index));
    }
    assert_eq!(display.position(&Place::More(id)), None);
}

#[test]
fn a_band_takes_only_the_files_it_touches_and_keeps_those_off_the_page() {
    let mut display = Display {
        total: 7,
        revision: Some(1),
        ..Display::default()
    };
    let far = group(3, &["far.pdf"]);
    display.append([
        group(1, &["a.pdf", "b.pdf", "c.pdf", "d.pdf", "e.pdf"]),
        group(2, &["f.pdf"]),
        far,
    ]);
    let (letter, other) = (MessageId::new(1), MessageId::new(3));
    let file = |part: &str| Place::File(letter, PartId(part.into()));
    let count = |display: &Display, places: &[Place]| {
        display.banded(&places.iter().cloned().collect()).count
    };
    // An open letter's row stands for nothing, "more" for what it hides.
    assert_eq!(count(&display, &[Place::Group(letter)]), 0);
    assert_eq!(count(&display, &[Place::Group(letter), file("0")]), 1);
    assert_eq!(count(&display, &[file("2"), Place::More(letter)]), 3);

    let banded = display.banded(&HashSet::from([file("2"), Place::More(letter)]));
    assert_eq!(display.marks(0, &banded), Some((false, true)));
    assert_eq!(display.marks(1, &banded), Some((false, false)));
    assert_eq!(display.marks(3, &banded), Some((true, false)));
    assert_eq!(display.marks(4, &banded), Some((true, false)));

    display.toggle(letter);
    assert_eq!(count(&display, &[Place::Group(letter)]), 5);

    // The last letter goes to a page that is not loaded, still selected.
    display.select(other, None);
    display.next = Some(1);
    display.replace(vec![group(2, &["f.pdf"])]);
    let mut places: HashSet<_> = display.choices.selection.places().collect();
    places.insert(Place::File(MessageId::new(2), PartId("0".into())));
    let banded = display.banded(&places);
    display.set_selection(banded);
    assert_eq!(display.choices.selection.count, 2);
    assert_eq!(display.selected_bytes(), 200);
}

#[test]
fn another_order_keeps_the_choices_and_another_search_does_not() {
    let question = |query: &str, sort| {
        (
            Mailboxes::new(),
            AttachmentFilter {
                query: query.into(),
                sort,
                ..Default::default()
            },
        )
    };
    let mut display = Display::default();
    assert!(display.ask(question("plan", ui::attachments::Sort::Newest)));
    display.append([group(1, &["plan.pdf"])]);
    display.select(MessageId::new(1), None);
    assert!(!display.ask(question("plan", ui::attachments::Sort::Newest)));
    assert!(display.ask(question("plan", ui::attachments::Sort::Largest)));
    assert_eq!(display.choices.selection.count, 1);
    assert!(display.ask(question("plane", ui::attachments::Sort::Largest)));
    assert_eq!(display.choices.selection.count, 0);
}

#[test]
fn unified_selection_survives_an_added_account_but_not_removal_or_a_new_delegation() {
    let first = AccountId::new(1);
    let other = AccountId::new(2);
    let mut display = Display::default();
    let ask = |display: &mut Display, accounts| {
        assert!(display.ask((accounts, AttachmentFilter::default())));
        display.replace(vec![group(1, &["plan.pdf"])]);
    };
    ask(&mut display, Mailboxes::from([(first, 0)]));
    display.select(MessageId::new(1), None);
    ask(&mut display, Mailboxes::from([(first, 0), (other, 0)]));
    assert_eq!(display.choices.selection.count, 1);
    ask(&mut display, Mailboxes::from([(first, 0)]));
    assert_eq!(display.choices.selection.count, 0);
    display.select(MessageId::new(1), None);
    ask(&mut display, Mailboxes::from([(first, 2)]));
    assert_eq!(display.choices.selection.count, 0);
}
