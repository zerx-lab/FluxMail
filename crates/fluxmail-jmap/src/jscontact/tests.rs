use std::collections::BTreeMap;

use fluxmail_engine::vcard::VCard;
use fluxmail_proto::{
    Bytes, ContactAddress, ContactDate, ContactEmail, ContactFields, ContactPhone, ContactPhoto,
    ContactUrl,
};
use serde_json::{Value, json};

use super::{Card, Object, create, etag, from_vcard, members_to_find, patch, read, to_vcard};

fn object(value: Value) -> Object {
    match value {
        Value::Object(object) => object,
        other => panic!("not an object: {other}"),
    }
}

fn server_card() -> Object {
    object(json!({
        "@type": "Card", "version": "1.0", "id": "x1", "uid": "urn:uuid:AB-1",
        "addressBookIds": { "b1": true },
        "updated": "2024-05-01T10:00:00Z",
        "name": {
            "@type": "Name", "full": "Ada King",
            "components": [
                { "kind": "given", "value": "Ada" },
                { "kind": "surname", "value": "King" },
                { "kind": "surname2", "value": "Byron" },
            ],
            "isOrdered": true,
        },
        "nicknames": { "n1": { "@type": "Nickname", "name": "Countess" } },
        "organizations": { "o1": { "@type": "Organization", "name": "Analytical Engines" } },
        "titles": { "t1": { "@type": "Title", "name": "Programmer", "kind": "title" } },
        "notes": { "k1": { "@type": "Note", "note": "Met in London." } },
        "emails": {
            "e1": { "@type": "EmailAddress", "address": "ada@example.org",
                    "contexts": { "work": true }, "pref": 1 },
            "e2": { "@type": "EmailAddress", "address": "ada@home.example" },
        },
        "phones": {
            "p1": { "@type": "Phone", "number": "+44 20 7946 0000",
                    "features": { "mobile": true } },
        },
        "addresses": {
            "a1": { "@type": "Address",
                    "components": [
                        { "kind": "number", "value": "12" },
                        { "kind": "name", "value": "St James's Square" },
                        { "kind": "locality", "value": "London" },
                        { "kind": "postcode", "value": "SW1" },
                        { "kind": "country", "value": "UK" },
                    ],
                    "contexts": { "private": true },
                    "timeZone": "Europe/London" },
        },
        "anniversaries": {
            "d1": { "@type": "Anniversary", "kind": "birth",
                    "date": { "@type": "PartialDate", "year": 1815, "month": 12, "day": 10 } },
            "d2": { "@type": "Anniversary", "kind": "wedding",
                    "date": { "@type": "PartialDate", "month": 7, "day": 8 } },
        },
        "links": { "l1": { "@type": "Link", "uri": "https://example.org/ada", "label": "Blog" } },
        "media": {
            "m1": { "@type": "Media", "kind": "photo", "mediaType": "image/png",
                    "uri": "data:image/png;base64,AQID" },
            "m2": { "@type": "Media", "kind": "logo", "uri": "https://example.org/logo.png" },
        },
        "keywords": { "friends": true, "vip": true },
        "preferredLanguages": { "en": { "pref": 1 } },
    }))
}

fn same_fields(card: &Object) -> Card {
    read(card, "x1")
}

#[test]
fn a_card_reads_as_the_fields_the_address_book_keeps() {
    let card = same_fields(&server_card());
    assert_eq!(card.uid, "urn:uuid:AB-1");
    assert_eq!(card.members, None);
    assert_eq!(card.updated, 1_714_557_600);
    let fields = card.fields;
    assert_eq!(
        (
            fields.name.as_str(),
            fields.given_name.as_str(),
            fields.family_name.as_str()
        ),
        ("Ada King", "Ada", "King")
    );
    assert_eq!(fields.nickname, "Countess");
    assert_eq!(fields.organization, "Analytical Engines");
    assert_eq!(fields.title, "Programmer");
    assert_eq!(fields.notes, "Met in London.");
    assert_eq!(
        fields.emails,
        vec![
            ContactEmail {
                address: "ada@example.org".into(),
                label: Some("work".into())
            },
            ContactEmail {
                address: "ada@home.example".into(),
                label: None
            },
        ]
    );
    assert_eq!(
        fields.phones,
        vec![ContactPhone {
            number: "+44 20 7946 0000".into(),
            label: Some("cell".into())
        }]
    );
    assert_eq!(
        fields.addresses,
        vec![ContactAddress {
            label: Some("home".into()),
            street: "12 St James's Square".into(),
            locality: "London".into(),
            postal_code: "SW1".into(),
            country: "UK".into(),
            ..ContactAddress::default()
        }]
    );
    assert_eq!(
        fields.birthday,
        Some(ContactDate {
            year: Some(1815),
            month: 12,
            day: 10
        })
    );
    assert_eq!(
        fields.anniversary,
        Some(ContactDate {
            year: None,
            month: 7,
            day: 8
        })
    );
    assert_eq!(
        fields.urls,
        vec![ContactUrl {
            url: "https://example.org/ada".into(),
            label: Some("blog".into())
        }]
    );
    assert_eq!(
        fields.photo,
        Some(ContactPhoto {
            media_type: "image/png".into(),
            data: Bytes(vec![1, 2, 3])
        })
    );
    let mut tags = fields.categories;
    tags.sort();
    assert_eq!(tags, ["friends", "vip"]);
}

#[test]
fn a_card_without_a_uid_is_named_by_its_id() {
    let mut card = server_card();
    card.remove("uid");
    assert_eq!(read(&card, "x1").uid, "x1");
}

#[test]
fn a_group_lists_its_members_by_the_keys_the_engine_keeps() {
    let card = object(json!({
        "id": "g1", "uid": "urn:uuid:G-1", "kind": "group",
        "name": { "full": "Team" },
        "members": { "urn:uuid:AAA-1": true, "bbb-2": true },
    }));
    let group = read(&card, "g1");
    assert_eq!(group.fields.name, "Team");
    assert_eq!(
        group.members,
        Some(vec!["aaa-1".to_owned(), "bbb-2".to_owned()])
    );
    let text = to_vcard(&card, "g1");
    assert!(text.contains("KIND:group"), "{text}");
}

#[test]
fn an_unchanged_card_needs_no_patch() {
    let card = server_card();
    assert!(patch(&card, &same_fields(&card), &BTreeMap::new()).is_empty());
}

#[test]
fn a_patch_touches_the_changed_entry_and_keeps_what_the_book_does_not_know() {
    let card = server_card();
    let mut wanted = same_fields(&card);
    wanted.fields.emails[0].address = "countess@example.org".into();
    wanted.fields.notes = "Met twice.".into();
    wanted.fields.categories = vec!["friends".into()];
    let patch = patch(&card, &wanted, &BTreeMap::new());
    let mut paths: Vec<&str> = patch.keys().map(String::as_str).collect();
    paths.sort_unstable();
    assert_eq!(paths, ["emails/e1", "keywords/vip", "notes/k1"]);
    // The entry keeps its `pref` and its work context.
    assert_eq!(
        patch["emails/e1"],
        json!({ "@type": "EmailAddress", "address": "countess@example.org",
                "contexts": { "work": true }, "pref": 1 })
    );
    assert_eq!(patch["keywords/vip"], Value::Null);
    assert_eq!(
        patch["notes/k1"],
        json!({ "@type": "Note", "note": "Met twice." })
    );
}

#[test]
fn entries_are_added_and_removed_by_key() {
    let card = server_card();
    let mut wanted = same_fields(&card);
    wanted.fields.emails.remove(1);
    wanted.fields.phones.push(ContactPhone {
        number: "555".into(),
        label: Some("work".into()),
    });
    let patch = patch(&card, &wanted, &BTreeMap::new());
    assert_eq!(patch["emails/e2"], Value::Null);
    let added = patch
        .iter()
        .find(|(path, _)| path.starts_with("phones/") && path.as_str() != "phones/p1")
        .map(|(_, value)| value.clone());
    assert_eq!(
        added,
        Some(json!({ "@type": "Phone", "number": "555", "contexts": { "work": true } }))
    );
    assert_eq!(patch.len(), 2);
}

#[test]
fn removing_every_entry_removes_the_property() {
    let card = server_card();
    let mut wanted = same_fields(&card);
    wanted.fields.emails.clear();
    wanted.fields.nickname.clear();
    wanted.fields.photo = None;
    let patch = patch(&card, &wanted, &BTreeMap::new());
    assert_eq!(patch["emails"], Value::Null);
    assert_eq!(patch["nicknames"], Value::Null);
    // The logo stays: only the photo entry goes.
    assert_eq!(patch["media/m1"], Value::Null);
    assert_eq!(patch.len(), 3);
}

#[test]
fn a_property_the_card_lacks_is_set_whole() {
    let card = object(json!({ "id": "x2", "uid": "u2", "name": { "full": "Bob" } }));
    let mut wanted = read(&card, "x2");
    wanted.fields.emails = vec![ContactEmail {
        address: "bob@example.org".into(),
        label: None,
    }];
    let patch = patch(&card, &wanted, &BTreeMap::new());
    assert_eq!(
        patch["emails"],
        json!({ "fm1": { "@type": "EmailAddress", "address": "bob@example.org" } })
    );
    assert_eq!(patch.len(), 1);
}

#[test]
fn group_members_are_patched_by_key() {
    let card = object(json!({
        "id": "g1", "uid": "g", "kind": "group", "name": { "full": "Team" },
        "members": { "aaa": true, "bbb": true },
    }));
    let mut wanted = read(&card, "g1");
    wanted.members = Some(vec!["aaa".into(), "ccc".into()]);
    let uids = BTreeMap::from([("ccc".to_owned(), "urn:uuid:CCC".to_owned())]);
    let patch = patch(&card, &wanted, &uids);
    assert_eq!(patch["members/bbb"], Value::Null);
    assert_eq!(patch["members/urn:uuid:CCC"], json!(true));
    assert_eq!(patch.len(), 2);
}

#[test]
fn department_changes_keep_the_full_jscontact_hierarchy_and_extra_organizations() {
    let mut card = object(json!({ "uid": "ada", "name": { "full": "Ada" } }));
    card.insert("organizations".into(), json!({
        "o1": {
            "@type": "Organization", "name": "Acme; Inc", "sortAs": "Acme",
            "units": [{"name": "R&D; Lab", "sortAs": "RD"}, {"name": "Team, A"}, {"name": "West"}]
        },
        "o2": {"name": "Previous"}
    }));
    let text = to_vcard(&card, "x");
    assert!(text.contains("ORG:Acme\\; Inc;R&D\\; Lab;Team\\, A;West"));
    let mut saved = from_vcard(&text).unwrap();
    assert_eq!(saved.fields.department.as_deref(), Some("R&D; Lab"));
    assert_eq!(saved.subunits, ["Team, A", "West"]);
    assert!(patch(&card, &saved, &BTreeMap::new()).is_empty());
    let copy = read(&create(&saved, "b2", &BTreeMap::new()), "x");
    assert_eq!(copy.subunits, saved.subunits);
    saved.fields.department = Some("Finance".into());
    let change = patch(&card, &saved, &BTreeMap::new());
    assert_eq!(change.len(), 1);
    assert_eq!(
        change["organizations/o1"],
        json!({
            "@type":"Organization", "name":"Acme; Inc", "sortAs": "Acme",
            "units":[{"name":"Finance", "sortAs":"RD"}, {"name":"Team, A"}, {"name":"West"}]
        })
    );
    saved.fields.department = Some(String::new());
    assert_eq!(
        patch(&card, &saved, &BTreeMap::new())["organizations/o1"]["units"][0]["name"],
        ""
    );
    saved.fields.department = None;
    saved.fields.organization = "New name".into();
    assert_eq!(
        patch(&card, &saved, &BTreeMap::new())["organizations/o1"]["units"],
        card["organizations"]["o1"]["units"]
    );
}

#[test]
fn renaming_a_group_keeps_what_its_vcard_does_not_hold() {
    let card = object(json!({
        "id": "g1", "uid": "g", "kind": "group", "name": { "full": "Team" },
        "members": { "aaa": true },
        "emails": { "e1": { "address": "team@example.org" } },
        "notes": { "n1": { "note": "Meets on Mondays" } },
        "keywords": { "work": true },
    }));
    // As the engine renames it.
    let mut kept = VCard::parse_all(&to_vcard(&card, "g1")).unwrap().remove(0);
    let mut fields = kept.fields();
    fields.name = "Crew".into();
    kept.apply(&fields, 0);
    let patch = patch(
        &card,
        &from_vcard(&kept.serialize()).unwrap(),
        &BTreeMap::new(),
    );
    assert_eq!(
        Value::Object(patch),
        json!({ "name": { "@type": "Name", "full": "Crew" } })
    );
}

#[test]
fn an_organization_can_have_only_a_department() {
    let mut card = object(json!({ "uid": "ada", "name": { "full": "Ada" } }));
    card.insert(
        "organizations".into(),
        json!({"o1": {"units": [{"name": "Field"}]}}),
    );
    let mut wanted = from_vcard(&to_vcard(&card, "x")).unwrap();
    assert_eq!(wanted.fields.organization, "");
    assert_eq!(wanted.fields.department.as_deref(), Some("Field"));
    assert!(patch(&card, &wanted, &BTreeMap::new()).is_empty());
    wanted.fields.department = Some(String::new());
    assert!(patch(&card, &wanted, &BTreeMap::new())["organizations"].is_null());
}

#[test]
fn a_member_listed_by_a_normalized_key_is_listed_by_its_uid() {
    let card = object(json!({
        "id": "g1", "uid": "g", "kind": "group", "name": { "full": "Team" },
        // `aaa` is what an earlier FluxMail wrote for `urn:uuid:AAA`, next to
        // the key another client wrote for the same card.
        "members": { "aaa": true, "urn:uuid:AAA": true, "bbb": true, "urn:uuid:CCC": true },
    }));
    let mut wanted = read(&card, "g1");
    wanted.members = Some(vec!["aaa".into(), "bbb".into()]);
    // `urn:uuid:CCC` leaves; a key that is no member key needs no looking up.
    assert_eq!(
        members_to_find(&card, &wanted),
        BTreeMap::from([("aaa".to_owned(), true), ("bbb".to_owned(), true)])
    );
    let uids = BTreeMap::from([("aaa".to_owned(), "urn:uuid:AAA".to_owned())]);
    let patch = patch(&card, &wanted, &uids);
    assert_eq!(
        Value::Object(patch),
        json!({ "members/aaa": null, "members/urn:uuid:CCC": null })
    );
}

#[test]
fn a_new_card_reads_back_as_what_it_was_made_from() {
    let wanted = Card {
        uid: "urn:uuid:n-1".into(),
        fields: ContactFields {
            name: "Grace Hopper".into(),
            given_name: "Grace".into(),
            family_name: "Hopper".into(),
            emails: vec![ContactEmail {
                address: "grace@example.org".into(),
                label: Some("work".into()),
            }],
            phones: vec![ContactPhone {
                number: "1".into(),
                label: Some("fax".into()),
            }],
            organization: "Navy".into(),
            department: Some("Computing".into()),
            title: "Rear Admiral".into(),
            birthday: Some(ContactDate {
                year: Some(1906),
                month: 12,
                day: 9,
            }),
            urls: vec![ContactUrl {
                url: "https://example.org".into(),
                label: None,
            }],
            photo: Some(ContactPhoto {
                media_type: "image/jpeg".into(),
                data: Bytes(vec![9, 8, 7]),
            }),
            categories: vec!["pioneers".into()],
            ..ContactFields::default()
        },
        members: None,
        subunits: Vec::new(),
        updated: 0,
    };
    let card = create(&wanted, "b1", &BTreeMap::new());
    assert_eq!(card["addressBookIds"], json!({ "b1": true }));
    assert_eq!(card["uid"], "urn:uuid:n-1");
    let back = read(&card, "x");
    assert_eq!(back.fields, wanted.fields);
    assert_eq!(back.uid, wanted.uid);
}

#[test]
fn a_new_group_is_a_group_card() {
    let wanted = Card {
        uid: "g-1".into(),
        fields: ContactFields {
            name: "Team".into(),
            ..ContactFields::default()
        },
        members: Some(vec!["aaa".into()]),
        subunits: Vec::new(),
        updated: 0,
    };
    let uids = BTreeMap::from([("aaa".to_owned(), "urn:uuid:AAA".to_owned())]);
    let card = create(&wanted, "b1", &uids);
    assert_eq!(card["kind"], "group");
    assert_eq!(card["members"], json!({ "urn:uuid:AAA": true }));
}

#[test]
fn the_entity_tag_follows_the_content_and_not_the_key_order() {
    let a = object(
        json!({ "id": "1", "name": { "full": "A" }, "emails": { "x": { "address": "a" } } }),
    );
    let b = object(
        json!({ "emails": { "x": { "address": "a" } }, "name": { "full": "A" }, "id": "1" }),
    );
    let c = object(
        json!({ "id": "1", "name": { "full": "B" }, "emails": { "x": { "address": "a" } } }),
    );
    assert_eq!(etag(&a), etag(&b));
    assert_ne!(etag(&a), etag(&c));
}

#[test]
fn the_name_split_the_vcard_writer_guesses_is_not_an_edit() {
    let card = object(json!({ "id": "x", "uid": "u", "name": { "full": "Ada King" } }));
    let back = from_vcard(&to_vcard(&card, "x")).unwrap();
    // The writer made up a given and family name from the full one.
    assert!(!back.fields.given_name.is_empty() || !back.fields.family_name.is_empty());
    assert!(patch(&card, &back, &BTreeMap::new()).is_empty());
    // A name the person edited is written, split as the writer split it.
    let renamed = from_vcard(&to_vcard(
        &object(json!({ "id": "x", "uid": "u", "name": { "full": "Ada Byron" } })),
        "x",
    ))
    .unwrap();
    let patch = patch(&card, &renamed, &BTreeMap::new());
    assert_eq!(patch["name"]["full"], "Ada Byron");
}
