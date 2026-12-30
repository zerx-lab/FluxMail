//! The contact session against a fake Graph server on loopback HTTP, and
//! the mapping between a Graph contact and the engine's fields.

use fluxmail_engine::vcard::VCard;
use fluxmail_engine::{
    AddressBookSession, BookChanges, BookState, Condition, Credential, Login, RemoteCard,
    RemoteEntry, RemoteError, RemoteErrorKind, Removed, StoreConnector, Stored,
};
use fluxmail_proto::{
    Bytes, ContactAddress, ContactDate, ContactEmail, ContactFields, ContactPhone, ContactPhoto,
    ContactUrl,
};
use serde_json::{Value, json};

use super::contact;
use crate::GraphConnector;
use crate::fake::contacts::CONTACTS;
use crate::fake::{FakeGraph, TOKEN};

// ---- the mapping --------------------------------------------------------

/// A contact as Outlook keeps it, with properties the engine does not model.
fn ada() -> Value {
    json!({
        "displayName": "Ada King",
        "givenName": "Ada",
        "surname": "King",
        "middleName": "Augusta",
        "nickName": "Countess",
        "companyName": "Analytical Engines",
        "jobTitle": "Mathematician",
        "department": "Notes",
        "manager": "Charles",
        "fileAs": "King, Ada",
        "imAddresses": ["ada@im.example"],
        "personalNotes": "first programmer",
        "businessHomePage": "https://ada.example.org",
        "emailAddresses": [
            { "name": "Ada", "address": "ada@example.org" },
            { "name": "Ada at home", "address": "ada@home.example" },
        ],
        "businessPhones": ["+44 1"],
        "homePhones": ["+44 2", "+44 3"],
        "mobilePhone": "+44 4",
        "homeAddress": { "street": "1 Home Rd", "city": "London", "countryOrRegion": "UK" },
        "businessAddress": { "street": "2 Work St", "postalCode": "W1" },
        "birthday": "1815-12-10T00:00:00Z",
        "categories": ["Blue category"],
    })
}

/// The fields of `contact` after the vCard the engine keeps it as.
fn through_a_card(contact: &Value) -> ContactFields {
    let fields = contact::fields_of(contact, None);
    let text = VCard::new("c1", &fields, 0).serialize();
    VCard::parse_all(&text).unwrap().remove(0).fields()
}

fn patch(contact: &Value, fields: &ContactFields) -> Value {
    Value::Object(contact::patch(contact, fields))
}

#[test]
fn a_contact_reads_as_fields_and_writes_back_as_nothing() {
    let contact = ada();
    let fields = through_a_card(&contact);

    assert_eq!(fields.name, "Ada King");
    assert_eq!(fields.given_name, "Ada");
    assert_eq!(fields.family_name, "King");
    assert_eq!(fields.nickname, "Countess");
    assert_eq!(fields.organization, "Analytical Engines");
    assert_eq!(fields.department.as_deref(), Some("Notes"));
    assert_eq!(fields.title, "Mathematician");
    assert_eq!(fields.notes, "first programmer");
    let addresses: Vec<&str> = fields.emails.iter().map(|e| e.address.as_str()).collect();
    assert_eq!(addresses, ["ada@example.org", "ada@home.example"]);
    let phones: Vec<(&str, Option<&str>)> = fields
        .phones
        .iter()
        .map(|phone| (phone.number.as_str(), phone.label.as_deref()))
        .collect();
    assert_eq!(
        phones,
        [
            ("+44 4", Some("cell")),
            ("+44 1", Some("work")),
            ("+44 2", Some("home")),
            ("+44 3", Some("home")),
        ]
    );
    let places: Vec<(Option<&str>, &str)> = fields
        .addresses
        .iter()
        .map(|address| (address.label.as_deref(), address.street.as_str()))
        .collect();
    assert_eq!(
        places,
        [(Some("home"), "1 Home Rd"), (Some("work"), "2 Work St")]
    );
    assert_eq!(
        fields.birthday,
        Some(ContactDate {
            year: Some(1815),
            month: 12,
            day: 10
        })
    );
    assert_eq!(fields.categories, ["Blue category"]);
    assert_eq!(
        fields.urls,
        [ContactUrl {
            url: "https://ada.example.org".to_owned(),
            label: Some("work".to_owned())
        }]
    );

    assert_eq!(patch(&contact, &fields), json!({}));
}

#[test]
fn graph_writes_a_department_only_if_explicitly_changed_or_cleared() {
    let contact = ada();
    let mut fields = through_a_card(&contact);
    fields.department = Some("Accounts".into());
    assert_eq!(patch(&contact, &fields), json!({"department": "Accounts"}));
    fields.department = Some(String::new());
    assert_eq!(patch(&contact, &fields), json!({"department": null}));
    fields.department = None;
    fields.title = "Lead".into();
    assert_eq!(patch(&contact, &fields), json!({"jobTitle": "Lead"}));
}

#[test]
fn an_edit_sends_only_the_property_that_changed() {
    let contact = ada();
    let mut fields = through_a_card(&contact);
    fields.title = "Countess of Lovelace".to_owned();
    assert_eq!(
        patch(&contact, &fields),
        json!({ "jobTitle": "Countess of Lovelace" })
    );

    let mut fields = through_a_card(&contact);
    fields.nickname.clear();
    fields
        .phones
        .retain(|phone| phone.label.as_deref() != Some("work"));
    assert_eq!(
        patch(&contact, &fields),
        json!({ "nickName": null, "businessPhones": [] })
    );
}

#[test]
fn a_new_name_goes_with_the_display_name_graph_would_rebuild() {
    let contact = ada();
    let mut fields = through_a_card(&contact);
    fields.given_name = "Augusta".to_owned();
    assert_eq!(
        patch(&contact, &fields),
        json!({ "givenName": "Augusta", "displayName": "Ada King" })
    );
}

#[test]
fn a_name_the_card_writer_split_is_not_an_edit_of_the_structured_name() {
    // The contact has a display name and nothing else of a name.
    let contact = json!({ "displayName": "Ada King" });
    let fields = through_a_card(&contact);
    assert_eq!(fields.given_name, "Ada");
    assert_eq!(patch(&contact, &fields), json!({}));

    let mut renamed = fields.clone();
    renamed.name = "Ada Byron".to_owned();
    renamed.given_name = "Ada".to_owned();
    renamed.family_name = "Byron".to_owned();
    assert_eq!(
        patch(&contact, &renamed),
        json!({ "displayName": "Ada Byron" })
    );
}

#[test]
fn a_contact_without_a_display_name_is_named_after_its_parts() {
    let contact = json!({ "givenName": "Ada", "surname": "King" });
    assert_eq!(contact::fields_of(&contact, None).name, "Ada King");
}

#[test]
fn email_addresses_keep_the_entries_graph_has() {
    let contact = ada();
    let mut fields = through_a_card(&contact);
    fields.emails.push(ContactEmail {
        address: "ada@work.example".to_owned(),
        label: None,
    });
    let entries = contact["emailAddresses"].as_array().unwrap();
    assert_eq!(
        patch(&contact, &fields),
        json!({ "emailAddresses": [
            entries[0],
            entries[1],
            { "name": "Ada King", "address": "ada@work.example" },
        ] })
    );

    let mut fields = through_a_card(&contact);
    fields.emails.remove(0);
    assert_eq!(
        patch(&contact, &fields),
        json!({ "emailAddresses": [entries[1]] })
    );
}

#[test]
fn what_outlook_has_no_place_for_is_fitted_or_left_out() {
    let phone = |number: &str, label: Option<&str>| ContactPhone {
        number: number.to_owned(),
        label: label.map(str::to_owned),
    };
    let address = |label: &str, street: &str| ContactAddress {
        label: Some(label.to_owned()),
        street: street.to_owned(),
        ..ContactAddress::default()
    };
    let fields = ContactFields {
        name: "Grace".to_owned(),
        emails: ["a@x", "b@x", "c@x", "d@x"]
            .iter()
            .map(|address| ContactEmail {
                address: (*address).to_owned(),
                label: None,
            })
            .collect(),
        // One mobile number; the other kinds are two each.
        phones: vec![
            phone("1", Some("cell")),
            phone("2", Some("cell")),
            phone("3", Some("work")),
            phone("4", Some("fax")),
            phone("5", Some("home")),
            phone("6", None),
        ],
        // One address of each kind: the second `home` goes to the free
        // place, and the parts the three places lack join the street.
        addresses: vec![
            address("home", "H1"),
            address("home", "H2"),
            ContactAddress {
                label: Some("work".to_owned()),
                po_box: "Box 7".to_owned(),
                street: "W1".to_owned(),
                extended: "Floor 3".to_owned(),
                ..ContactAddress::default()
            },
            address("home", "H3"),
        ],
        urls: vec![
            ContactUrl {
                url: "https://one.example".to_owned(),
                label: Some("home".to_owned()),
            },
            ContactUrl {
                url: "https://two.example".to_owned(),
                label: None,
            },
        ],
        // Outlook has no birthday without a year.
        birthday: Some(ContactDate {
            year: None,
            month: 5,
            day: 17,
        }),
        ..ContactFields::default()
    };
    let body = patch(&json!({}), &fields);
    assert_eq!(body["emailAddresses"].as_array().unwrap().len(), 3);
    assert_eq!(body["mobilePhone"], "1");
    assert_eq!(body["businessPhones"], json!(["2", "3"]));
    assert_eq!(body["homePhones"], json!(["5"]));
    assert_eq!(body["homeAddress"], json!({ "street": "H1" }));
    assert_eq!(
        body["businessAddress"],
        json!({ "street": "W1\nFloor 3\nBox 7" })
    );
    assert_eq!(body["otherAddress"], json!({ "street": "H2" }));
    assert_eq!(body["businessHomePage"], "https://one.example");
    assert!(body.get("birthday").is_none());

    // A contact that has a birthday keeps it when the card has none with a
    // year.
    let contact = json!({ "birthday": "1990-05-17T00:00:00Z" });
    assert!(patch(&contact, &fields).get("birthday").is_none());
}

#[test]
fn a_birthday_with_a_year_is_a_midnight_timestamp() {
    let fields = ContactFields {
        birthday: Some(ContactDate {
            year: Some(1990),
            month: 5,
            day: 7,
        }),
        ..ContactFields::default()
    };
    assert_eq!(
        patch(&json!({}), &fields),
        json!({ "birthday": "1990-05-07T00:00:00Z" })
    );
}

// ---- the session ---------------------------------------------------------

fn login(username: &str) -> Login<'_> {
    Login {
        username,
        credential: Credential::Bearer(TOKEN),
    }
}

fn open_as(fake: &FakeGraph, username: &str) -> Result<Box<dyn AddressBookSession>, RemoteError> {
    GraphConnector::at(&fake.api()).address_book("", &login(username))
}

fn open(fake: &FakeGraph) -> Box<dyn AddressBookSession> {
    open_as(fake, "").unwrap()
}

/// The `href` of the default book.
fn book() -> String {
    format!("{CONTACTS}/")
}

fn add(fake: &FakeGraph, data: Value) -> String {
    fake.state().contacts.add(CONTACTS, &data)
}

fn assert_clean(fake: &FakeGraph) {
    assert_eq!(fake.state().violations, Vec::<String>::new());
}

fn seen(fake: &FakeGraph) -> usize {
    fake.state().requests.len()
}

/// `METHOD /path` of every request since `mark`, queries cut off.
fn calls_since(fake: &FakeGraph, mark: usize) -> Vec<String> {
    fake.state()
        .requests
        .iter()
        .skip(mark)
        .map(|request| {
            let path = request.target.split('?').next().unwrap_or("");
            format!("{} {path}", request.method)
        })
        .collect()
}

fn hrefs(entries: &[RemoteEntry]) -> Vec<&str> {
    entries.iter().map(|entry| entry.href.as_str()).collect()
}

fn full(session: &mut dyn AddressBookSession) -> (BookState, Vec<RemoteEntry>) {
    match session.changes(&book(), &BookState::default()).unwrap() {
        BookChanges::Full { state, entries } => (state, entries),
        other => panic!("not a full listing: {other:?}"),
    }
}

fn fetch_one(session: &mut dyn AddressBookSession, id: &str) -> RemoteCard {
    session
        .fetch(&book(), &[id.to_owned()])
        .unwrap()
        .cards
        .into_iter()
        .next()
        .unwrap_or_else(|| panic!("no card {id}"))
}

fn fields_of(vcard: &str) -> ContactFields {
    VCard::parse_all(vcard).unwrap().remove(0).fields()
}

fn card_of(fields: &ContactFields) -> String {
    VCard::new("local", fields, 0).serialize()
}

fn change_key(fake: &FakeGraph, id: &str) -> String {
    fake.state().contacts.item(id).unwrap().change_key()
}

fn jpeg(bytes: &[u8]) -> ContactPhoto {
    ContactPhoto {
        media_type: "image/jpeg".to_owned(),
        data: Bytes(bytes.to_vec()),
    }
}

// ---- books ----------------------------------------------------------------

#[test]
fn the_default_folder_comes_first_then_the_folders_under_it() {
    let fake = FakeGraph::start();
    fake.state().contacts.folder("f1", "Friends");
    fake.state().contacts.folder("f2", "Work");
    fake.state().page_cap = 1;
    let mut session = open(&fake);

    let books = session.address_books().unwrap();
    let books: Vec<(&str, &str)> = books
        .iter()
        .map(|book| (book.href.as_str(), book.name.as_str()))
        .collect();
    assert_eq!(
        books,
        [
            ("contacts-id/", "Contacts"),
            ("f1/", "Friends"),
            ("f2/", "Work")
        ]
    );
    assert_clean(&fake);
}

#[test]
fn a_contact_names_the_default_folder_where_graph_does_not_know_its_name() {
    let fake = FakeGraph::start();
    fake.state().contacts.no_alias = true;
    add(&fake, json!({ "displayName": "Ada" }));
    let mut session = open(&fake);
    assert_eq!(session.address_books().unwrap()[0].href, "contacts-id/");

    // An empty default folder has nobody to name it, and the books are not
    // guessed: a book that vanished would take its contacts with it.
    let empty = FakeGraph::start();
    empty.state().contacts.no_alias = true;
    let error = open_as(&empty, "").err().expect("no default folder");
    assert_eq!(error.kind, RemoteErrorKind::Protocol);
}

#[test]
fn a_token_without_the_contacts_scope_is_unsupported_and_leaves_mail_alone() {
    let fake = FakeGraph::start();
    fake.state().contacts.denied = true;
    let error = open_as(&fake, "").err().expect("denied");
    assert_eq!(error.kind, RemoteErrorKind::Unsupported);

    let mut mail = GraphConnector::at(&fake.api())
        .connect("", &login(""))
        .unwrap();
    assert!(!mail.folders().unwrap().is_empty());
}

// ---- reading ----------------------------------------------------------------

#[test]
fn a_first_listing_pages_through_every_contact_of_the_book() {
    let fake = FakeGraph::start();
    fake.state().page_cap = 2;
    let ids: Vec<String> = (1..=5)
        .map(|n| add(&fake, json!({ "displayName": format!("Person {n}") })))
        .collect();
    fake.state().contacts.folder("f1", "Friends");
    fake.state()
        .contacts
        .add("f1", &json!({ "displayName": "Elsewhere" }));
    let mut session = open(&fake);

    let mark = seen(&fake);
    let (state, entries) = full(&mut *session);
    assert_eq!(hrefs(&entries), ids);
    assert_eq!(entries[0].etag, change_key(&fake, "c1"));
    assert!(state.sync_token.is_some());
    let deltas = calls_since(&fake, mark)
        .into_iter()
        .filter(|call| call.ends_with("/contacts/delta"))
        .count();
    assert_eq!(deltas, 3, "pages of 2, 2 and 1");
    assert_clean(&fake);
}

#[test]
fn contacts_read_while_listing_are_not_read_again_for_the_cards() {
    let fake = FakeGraph::start();
    let id = add(&fake, ada());
    let mut session = open(&fake);
    let (_, entries) = full(&mut *session);
    assert_eq!(hrefs(&entries), [id.as_str()]);

    let mark = seen(&fake);
    let card = fetch_one(&mut *session, &id);
    assert_eq!(card.href, id);
    assert_eq!(card.etag, entries[0].etag);
    let fields = fields_of(&card.vcard);
    assert_eq!(fields.name, "Ada King");
    assert_eq!(fields.organization, "Analytical Engines");
    // Only the picture is asked for; Outlook has no flag that says whether
    // a contact has one.
    assert_eq!(
        calls_since(&fake, mark),
        ["GET /v1.0/me/contacts/c1/photo/$value"]
    );

    // What was read is given out once.
    let mark = seen(&fake);
    assert_eq!(fetch_one(&mut *session, &id).href, id);
    assert!(calls_since(&fake, mark).contains(&"GET /v1.0/me/contacts/c1".to_owned()));
    assert!(
        session
            .fetch(&book(), &["nobody".to_owned()])
            .unwrap()
            .cards
            .is_empty()
    );
    assert_clean(&fake);
}

#[test]
fn a_later_listing_names_what_changed_and_what_went() {
    let fake = FakeGraph::start();
    for n in 1..=3 {
        add(&fake, json!({ "displayName": format!("Person {n}") }));
    }
    let mut session = open(&fake);
    let (state, _) = full(&mut *session);

    fake.state()
        .contacts
        .change("c1", &json!({ "jobTitle": "Boss" }));
    fake.state().contacts.remove("c2");
    let fresh = add(&fake, json!({ "displayName": "Person 4" }));

    let BookChanges::Delta {
        state: next,
        changed,
        removed,
    } = session.changes(&book(), &state).unwrap()
    else {
        panic!("not a delta");
    };
    assert_eq!(hrefs(&changed), ["c1", fresh.as_str()]);
    assert_eq!(changed[0].etag, change_key(&fake, "c1"));
    assert_eq!(removed, ["c2"]);

    assert_eq!(
        session.changes(&book(), &next).unwrap(),
        BookChanges::Unchanged
    );
    assert_clean(&fake);
}

#[test]
fn a_contact_moved_to_another_folder_is_removed_from_the_one_it_left() {
    let fake = FakeGraph::start();
    fake.state().contacts.folder("f1", "Friends");
    add(&fake, json!({ "displayName": "Ada" }));
    let mut session = open(&fake);
    let (state, _) = full(&mut *session);

    fake.state().contacts.relocate("c1", "f1");
    let BookChanges::Delta {
        changed, removed, ..
    } = session.changes(&book(), &state).unwrap()
    else {
        panic!("not a delta");
    };
    assert!(changed.is_empty());
    assert_eq!(removed, ["c1"]);

    let BookChanges::Full { entries, .. } = session.changes("f1/", &BookState::default()).unwrap()
    else {
        panic!("not a full listing");
    };
    assert_eq!(hrefs(&entries), ["c1"]);
}

#[test]
fn a_delta_link_graph_no_longer_knows_starts_the_book_over() {
    let fake = FakeGraph::start();
    add(&fake, json!({ "displayName": "Ada" }));
    add(&fake, json!({ "displayName": "Bea" }));
    let mut session = open(&fake);
    let (state, _) = full(&mut *session);

    fake.state().expire_deltas();
    let BookChanges::Full {
        state: fresh,
        entries,
    } = session.changes(&book(), &state).unwrap()
    else {
        panic!("not a full listing");
    };
    assert_eq!(hrefs(&entries), ["c1", "c2"]);
    // The new link works.
    assert_eq!(
        session.changes(&book(), &fresh).unwrap(),
        BookChanges::Unchanged
    );
}

#[test]
fn one_picture_that_cannot_be_read_does_not_hold_the_other_contacts_back() {
    let fake = FakeGraph::start();
    let ids: Vec<String> = ["Ada", "Bob", "Cyd"]
        .iter()
        .map(|name| add(&fake, json!({ "displayName": name })))
        .collect();
    fake.state().contacts.photo_get_status = Some((vec![ids[1].clone()], 500));
    let mut session = open(&fake);
    let found = session.fetch(&book(), &ids).unwrap();
    let read: Vec<&str> = found.cards.iter().map(|card| card.href.as_str()).collect();
    assert_eq!(read, [ids[0].as_str(), ids[2].as_str()]);
    assert_eq!(found.unread, [ids[1].clone()]);

    // A permission or a server that is away is about all of them.
    for status in [403, 503] {
        fake.state().contacts.photo_get_status = Some((vec![ids[1].clone()], status));
        assert!(session.fetch(&book(), &ids).is_err(), "{status}");
    }
}

#[test]
fn contacts_after_any_number_that_fail_are_still_read() {
    let fake = FakeGraph::start();
    let ids: Vec<String> = (0..7)
        .map(|n| add(&fake, json!({ "displayName": format!("C{n}") })))
        .collect();
    fake.state().contacts.photo_get_status = Some((ids[..5].to_vec(), 500));
    let mut session = open(&fake);
    let found = session.fetch(&book(), &ids).unwrap();
    let read: Vec<&str> = found.cards.iter().map(|card| card.href.as_str()).collect();
    assert_eq!(read, [ids[5].as_str(), ids[6].as_str()]);
    assert_eq!(found.unread, ids[..5]);
}

#[test]
fn a_picture_comes_with_the_card() {
    let fake = FakeGraph::start();
    let id = add(&fake, json!({ "displayName": "Ada" }));
    fake.state()
        .contacts
        .set_photo(&id, "image/png", &[1, 2, 3]);
    let mut session = open(&fake);
    let fields = fields_of(&fetch_one(&mut *session, &id).vcard);
    assert_eq!(
        fields.photo,
        Some(ContactPhoto {
            media_type: "image/png".to_owned(),
            data: Bytes(vec![1, 2, 3])
        })
    );
}

// ---- writing ------------------------------------------------------------------

#[test]
fn a_new_contact_gets_the_id_the_server_gives_it() {
    let fake = FakeGraph::start();
    let mut session = open(&fake);
    let fields = ContactFields {
        // The structured name is not what the name alone would be split as.
        name: "Dr Grace Hopper".to_owned(),
        given_name: "Grace".to_owned(),
        family_name: "Hopper".to_owned(),
        emails: vec![ContactEmail {
            address: "grace@example.org".to_owned(),
            label: None,
        }],
        phones: vec![ContactPhone {
            number: "+1 555".to_owned(),
            label: Some("cell".to_owned()),
        }],
        organization: "Navy".to_owned(),
        ..ContactFields::default()
    };

    let stored = session
        .put(
            &format!("{}local.vcf", book()),
            &card_of(&fields),
            &Condition::Create,
        )
        .unwrap();
    let Stored::Saved {
        href: Some(id),
        etag: Some(etag),
    } = stored
    else {
        panic!("not saved with an id: {stored:?}");
    };
    assert_eq!(id, "c1");
    assert_eq!(etag, change_key(&fake, &id));
    let state = fake.state();
    let (folder, body) = &state.contacts.posts[0];
    assert_eq!(folder, CONTACTS);
    assert_eq!(
        *body,
        json!({
            "displayName": "Dr Grace Hopper",
            "givenName": "Grace",
            "surname": "Hopper",
            "companyName": "Navy",
            "emailAddresses": [{ "name": "Dr Grace Hopper", "address": "grace@example.org" }],
            "mobilePhone": "+1 555",
        })
    );
    drop(state);
    assert_clean(&fake);
}

#[test]
fn a_new_contact_goes_into_the_folder_its_book_names_with_its_picture() {
    let fake = FakeGraph::start();
    fake.state().contacts.folder("f1", "Friends");
    let mut session = open(&fake);
    let fields = ContactFields {
        name: "Ada".to_owned(),
        photo: Some(jpeg(&[7, 7])),
        ..ContactFields::default()
    };
    let Stored::Saved {
        href: Some(id),
        etag: Some(etag),
    } = session
        .put("f1/local.vcf", &card_of(&fields), &Condition::Create)
        .unwrap()
    else {
        panic!("not saved");
    };
    let state = fake.state();
    assert_eq!(state.contacts.posts[0].0, "f1");
    assert_eq!(
        state.contacts.photo_puts,
        [(id.clone(), "image/jpeg".to_owned(), 2)]
    );
    // The picture changed the contact after it was made.
    assert_eq!(etag, state.contacts.item(&id).unwrap().change_key());
    drop(state);
    assert_clean(&fake);
}

#[test]
fn an_edit_sends_only_what_differs_and_leaves_the_rest_of_the_contact_alone() {
    let fake = FakeGraph::start();
    let id = add(&fake, ada());
    let mut session = open(&fake);
    let card = fetch_one(&mut *session, &id);

    let mut fields = fields_of(&card.vcard);
    fields.title = "Countess".to_owned();
    let stored = session
        .put(&id, &card_of(&fields), &Condition::Match(card.etag.clone()))
        .unwrap();
    let Stored::Saved { href: None, etag } = stored else {
        panic!("not saved in place: {stored:?}");
    };
    assert_eq!(etag, Some(change_key(&fake, &id)));
    assert_ne!(etag, Some(card.etag));

    let state = fake.state();
    assert_eq!(
        state.contacts.patches,
        [(id.clone(), json!({ "jobTitle": "Countess" }))]
    );
    let held = state.contacts.item(&id).unwrap();
    for (key, value) in [
        ("middleName", json!("Augusta")),
        ("department", json!("Notes")),
        ("manager", json!("Charles")),
        ("fileAs", json!("King, Ada")),
        ("imAddresses", json!(["ada@im.example"])),
    ] {
        assert_eq!(held.data[key], value, "{key}");
    }
    assert_eq!(held.data["jobTitle"], "Countess");
    drop(state);
    assert_clean(&fake);
}

#[test]
fn a_card_that_says_nothing_new_writes_nothing() {
    let fake = FakeGraph::start();
    let id = add(&fake, ada());
    let mut session = open(&fake);
    let card = fetch_one(&mut *session, &id);

    let mark = seen(&fake);
    let stored = session
        .put(&id, &card.vcard, &Condition::Match(card.etag.clone()))
        .unwrap();
    assert_eq!(
        stored,
        Stored::Saved {
            href: None,
            etag: Some(card.etag)
        }
    );
    assert!(
        calls_since(&fake, mark)
            .iter()
            .all(|call| call.starts_with("GET ")),
        "{:?}",
        calls_since(&fake, mark)
    );
    assert!(fake.state().contacts.patches.is_empty());
    assert_clean(&fake);
}

#[test]
fn a_contact_somebody_else_changed_is_a_conflict() {
    let fake = FakeGraph::start();
    let id = add(&fake, ada());
    let mut session = open(&fake);
    let card = fetch_one(&mut *session, &id);

    fake.state()
        .contacts
        .change(&id, &json!({ "jobTitle": "Somebody else's" }));
    let mut fields = fields_of(&card.vcard);
    fields.title = "Mine".to_owned();
    let stored = session
        .put(&id, &card_of(&fields), &Condition::Match(card.etag))
        .unwrap();
    assert_eq!(stored, Stored::Conflict { href: None });
    assert!(fake.state().contacts.patches.is_empty());

    // So is one that is gone.
    let stored = session
        .put("c9", &card_of(&fields), &Condition::Match("x".to_owned()))
        .unwrap();
    assert_eq!(stored, Stored::Conflict { href: None });
}

#[test]
fn a_read_only_folder_refuses_the_edit_and_the_server_wins() {
    let fake = FakeGraph::start();
    let id = add(&fake, ada());
    let mut session = open(&fake);
    let card = fetch_one(&mut *session, &id);
    fake.state().contacts.read_only = true;

    let mut fields = fields_of(&card.vcard);
    fields.title = "Mine".to_owned();
    assert_eq!(
        session
            .put(&id, &card_of(&fields), &Condition::Match(card.etag.clone()))
            .unwrap(),
        Stored::Conflict { href: None }
    );
    assert_eq!(session.delete(&id, &card.etag).unwrap(), Removed::Conflict);
    let error = session
        .put("contacts-id/x.vcf", &card_of(&fields), &Condition::Create)
        .unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Unsupported);
}

#[test]
fn a_contact_is_removed_when_it_is_the_version_the_engine_knows() {
    let fake = FakeGraph::start();
    let id = add(&fake, ada());
    let mut session = open(&fake);
    let etag = change_key(&fake, &id);

    // The wrong version is left alone.
    assert_eq!(
        session.delete(&id, "someone-elses").unwrap(),
        Removed::Conflict
    );
    assert!(fake.state().contacts.item(&id).is_some());

    assert_eq!(session.delete(&id, &etag).unwrap(), Removed::Removed);
    assert!(fake.state().contacts.item(&id).is_none());
    assert_eq!(session.delete(&id, &etag).unwrap(), Removed::Missing);
    assert_clean(&fake);
}

#[test]
fn a_group_card_is_refused() {
    let fake = FakeGraph::start();
    let mut session = open(&fake);
    let group = VCard::new_group("g", "Friends", &[], 0).serialize();
    let error = session
        .put("contacts-id/g.vcf", &group, &Condition::Create)
        .unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Unsupported);
    assert!(fake.state().contacts.posts.is_empty());
}

#[test]
fn text_that_is_no_card_is_refused_as_invalid() {
    let fake = FakeGraph::start();
    let mut session = open(&fake);
    let error = session
        .put("contacts-id/x.vcf", "hello", &Condition::Create)
        .unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::InvalidInput);
}

// ---- pictures ---------------------------------------------------------------

#[test]
fn a_picture_is_written_when_it_differs_and_never_removed() {
    let fake = FakeGraph::start();
    let id = add(&fake, json!({ "displayName": "Ada" }));
    fake.state()
        .contacts
        .set_photo(&id, "image/jpeg", &[1, 2, 3]);
    let mut session = open(&fake);
    let card = fetch_one(&mut *session, &id);

    // A different picture goes up.
    let mut fields = fields_of(&card.vcard);
    fields.photo = Some(jpeg(&[9, 9]));
    let Stored::Saved {
        etag: Some(etag), ..
    } = session
        .put(&id, &card_of(&fields), &Condition::Match(card.etag.clone()))
        .unwrap()
    else {
        panic!("not saved");
    };
    assert_eq!(etag, change_key(&fake, &id));
    assert_ne!(etag, card.etag);
    assert_eq!(
        fake.state().contacts.photo_puts,
        [(id.clone(), "image/jpeg".to_owned(), 2)]
    );
    assert!(fake.state().contacts.patches.is_empty());

    // The same one again goes nowhere.
    session
        .put(&id, &card_of(&fields), &Condition::Match(etag.clone()))
        .unwrap();
    assert_eq!(fake.state().contacts.photo_puts.len(), 1);

    // A card without a picture leaves the contact's (the API cannot remove
    // one).
    fields.photo = None;
    let mark = seen(&fake);
    session
        .put(&id, &card_of(&fields), &Condition::Match(etag))
        .unwrap();
    assert!(
        calls_since(&fake, mark)
            .iter()
            .all(|call| call.starts_with("GET ")),
        "{:?}",
        calls_since(&fake, mark)
    );
    assert_clean(&fake);
}

#[test]
fn a_picture_graph_refuses_does_not_undo_the_rest_of_the_edit() {
    let fake = FakeGraph::start();
    let id = add(&fake, json!({ "displayName": "Ada" }));
    let mut session = open(&fake);
    let card = fetch_one(&mut *session, &id);
    fake.state().contacts.photo_put_status = Some(415);

    let mut fields = fields_of(&card.vcard);
    fields.title = "Countess".to_owned();
    fields.photo = Some(jpeg(&[1]));
    let Stored::Saved {
        etag: Some(etag), ..
    } = session
        .put(&id, &card_of(&fields), &Condition::Match(card.etag))
        .unwrap()
    else {
        panic!("not saved");
    };
    assert_eq!(etag, change_key(&fake, &id));
    assert_eq!(
        fake.state().contacts.item(&id).unwrap().data["jobTitle"],
        "Countess"
    );
    assert!(fake.state().contacts.photos.is_empty());
}

#[test]
fn a_new_contact_whose_picture_could_not_be_sent_is_not_made_twice() {
    let fake = FakeGraph::start();
    fake.state().contacts.photo_put_status = Some(503);
    let mut session = open(&fake);
    let fields = ContactFields {
        name: "Ada".to_owned(),
        photo: Some(jpeg(&[7, 7])),
        ..ContactFields::default()
    };
    let stored = session
        .put(
            &format!("{}local.vcf", book()),
            &card_of(&fields),
            &Condition::Create,
        )
        .unwrap();
    let Stored::Partial {
        href: Some(id),
        etag: Some(etag),
        error,
    } = stored
    else {
        panic!("not saved in part: {stored:?}");
    };
    assert_eq!(error.kind, RemoteErrorKind::Unreachable);
    assert_eq!(etag, change_key(&fake, &id));

    // The picture alone goes up once Graph takes it.
    fake.state().contacts.photo_put_status = None;
    let stored = session
        .put(&id, &card_of(&fields), &Condition::Match(etag))
        .unwrap();
    assert!(
        matches!(&stored, Stored::Saved { etag: Some(etag), .. } if *etag == change_key(&fake, &id)),
        "{stored:?}"
    );
    let state = fake.state();
    assert_eq!(state.contacts.posts.len(), 1);
    assert!(state.contacts.patches.is_empty());
    assert!(state.contacts.photos.contains_key(&id));
}

#[test]
fn an_edit_whose_picture_could_not_be_sent_reports_the_tag_its_fields_got() {
    let fake = FakeGraph::start();
    let id = add(&fake, json!({ "displayName": "Ada" }));
    let mut session = open(&fake);
    let card = fetch_one(&mut *session, &id);
    fake.state().contacts.photo_put_status = Some(503);
    let mut fields = fields_of(&card.vcard);
    fields.title = "Countess".to_owned();
    fields.photo = Some(jpeg(&[1]));
    let stored = session
        .put(&id, &card_of(&fields), &Condition::Match(card.etag))
        .unwrap();
    let Stored::Partial {
        etag: Some(etag), ..
    } = stored
    else {
        panic!("not saved in part: {stored:?}");
    };
    assert_eq!(etag, change_key(&fake, &id));
    // With only the picture left, nothing is saved. A timeout (408) is no
    // more a refusal of the picture than a failing server.
    for status in [503, 408] {
        fake.state().contacts.photo_put_status = Some(status);
        let error = session
            .put(&id, &card_of(&fields), &Condition::Match(etag.clone()))
            .unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Unreachable, "{status}");
    }
}

// ---- shared mailboxes ----------------------------------------------------------

#[test]
fn a_shared_mailboxs_contacts_are_read_and_written_under_its_address() {
    let fake = FakeGraph::start();
    fake.state().shared.push("support@example.com".to_owned());
    let mut session = open_as(&fake, "support@example.com").unwrap();
    let mark = seen(&fake);
    assert_eq!(session.address_books().unwrap()[0].href, "contacts-id/");
    let _ = full(&mut *session);
    session
        .put(
            "contacts-id/x.vcf",
            &card_of(&ContactFields {
                name: "Ada".to_owned(),
                ..ContactFields::default()
            }),
            &Condition::Create,
        )
        .unwrap();

    let calls = calls_since(&fake, mark);
    assert_eq!(
        calls[0],
        "GET /v1.0/users/support%40example.com/contactFolders"
    );
    assert!(
        calls.contains(
            &"GET /v1.0/users/support%40example.com/contactFolders/contacts-id/contacts/delta"
                .to_owned()
        )
    );
    assert!(calls.contains(
        &"POST /v1.0/users/support%40example.com/contactFolders/contacts-id/contacts".to_owned()
    ));
    assert!(fake.state().contacts.item("c1").is_some());
    assert_clean(&fake);
}

#[test]
fn a_mailbox_the_person_was_not_given_has_no_contacts() {
    let fake = FakeGraph::start();
    let error = open_as(&fake, "finance@example.com")
        .err()
        .expect("refused");
    assert_eq!(error.kind, RemoteErrorKind::Unsupported);
}
