use fluxmail_proto::{
    Bytes, CardDavSettings, Command, Contact, ContactEmail, ContactFields, ContactId, ContactPhone,
    ContactSource, EmailAddress, Event, GraphSettings, OAuthProvider, Query, Response,
    ServerSettings,
};

use super::*;
use crate::driver::store::tests::NativeGrant;
use crate::engine::rig::{Rig, server};
use crate::testing::{MailBook, PASSWORD, unseen};
use crate::{RemoteErrorKind, SecretSlot, Secrets, TokenPurpose};

const BOOK: &str = "/dav/ada/contacts/";
const NOW: i64 = 1_800_000_000;

// ------------------------------------------------------------------ ranking

fn stored(
    id: i64,
    name: &str,
    address: &str,
    collected: bool,
    uses: u32,
    last_used: Option<i64>,
) -> StoredContact {
    StoredContact {
        contact: Contact {
            id: ContactId::new(id),
            fields: ContactFields {
                name: name.to_owned(),
                emails: vec![ContactEmail {
                    address: address.to_owned(),
                    label: None,
                }],
                ..ContactFields::default()
            },
            uid: format!("uid-{id}"),
            collected,
            uses,
            last_used,
            source: None,
        },
        link: None,
        vcard: None,
        members: None,
        state: ContactState::Clean,
    }
}

fn order(found: Vec<StoredContact>, search: &str, limit: u32) -> Vec<i64> {
    let terms: Vec<String> = search.split_whitespace().map(str::to_lowercase).collect();
    rank(found, &terms, NOW, limit)
        .iter()
        .map(|contact| contact.id.get())
        .collect()
}

#[test]
fn a_saved_contact_ranks_before_a_collected_one_however_often_the_latter_was_written_to() {
    let found = vec![
        stored(1, "Zed", "zed@example.org", true, 50, Some(NOW)),
        stored(2, "Amy", "amy@example.org", false, 0, None),
        stored(3, "Bea", "bea@example.org", true, 2, Some(NOW)),
    ];
    assert_eq!(order(found, "", 0), [2, 1, 3]);
}

#[test]
fn contacts_rank_by_how_often_and_how_recently_they_were_written_to() {
    let year = 365 * DAY;
    let found = vec![
        // 3 uses a year ago weigh less than 1 use yesterday.
        stored(1, "Old", "old@example.org", false, 3, Some(NOW - year)),
        stored(2, "Yesterday", "y@example.org", false, 1, Some(NOW - DAY)),
        // 2 uses last week.
        stored(3, "Week", "w@example.org", false, 2, Some(NOW - 7 * DAY)),
        stored(4, "Never", "n@example.org", false, 0, None),
    ];
    assert_eq!(order(found, "", 0), [3, 2, 1, 4]);
}

#[test]
fn a_word_matches_by_its_start_in_a_name_or_an_address() {
    let found = || {
        vec![
            stored(1, "Ada Lovelace", "ada@example.com", false, 0, None),
            stored(2, "Brad Adams", "brad@example.org", false, 0, None),
        ]
    };
    // A word of the name or a part of the address, never the middle of one.
    assert_eq!(order(found(), "lov", 0), [1]);
    assert_eq!(order(found(), "ove", 0), Vec::<i64>::new());
    assert_eq!(order(found(), "exam", 0), [1, 2]);
    assert_eq!(order(found(), "ada@exa", 0), [1]);
    // Every word must match.
    assert_eq!(order(found(), "ada love", 0), [1]);
    assert_eq!(order(found(), "ada zzz", 0), Vec::<i64>::new());
    // The match is without regard to case.
    assert_eq!(order(found(), "ADA", 0), [1, 2]);
}

#[test]
fn a_name_that_starts_with_the_word_ranks_before_one_that_has_it_inside() {
    let found = vec![
        stored(
            1,
            "Brad Adams",
            "brad@example.org",
            false,
            10,
            Some(NOW - DAY),
        ),
        stored(2, "Ada", "a@example.org", false, 0, None),
    ];
    assert_eq!(order(found, "ada", 0), [2, 1]);
}

#[test]
fn the_organization_and_a_phone_number_match_when_nothing_else_does() {
    let mut contact = stored(1, "Ada", "ada@example.com", false, 0, None);
    contact.contact.fields.organization = "Analytical Engines".to_owned();
    contact.contact.fields.phones = vec![ContactPhone {
        number: "+44 20 7946 0958".to_owned(),
        label: None,
    }];
    assert_eq!(order(vec![contact.clone()], "engines", 0), [1]);
    assert_eq!(order(vec![contact.clone()], "+44", 0), [1]);
    assert_eq!(order(vec![contact], "gines", 0), Vec::<i64>::new());
}

#[test]
fn a_contact_waiting_for_its_removal_is_never_listed() {
    let mut gone = stored(1, "Gone", "gone@example.org", false, 0, None);
    gone.state = ContactState::Deleted;
    assert_eq!(order(vec![gone], "", 0), Vec::<i64>::new());
}

#[test]
fn the_limit_is_the_asked_one_and_never_more_than_a_page() {
    let many = || -> Vec<StoredContact> {
        (1..=600)
            .map(|id| {
                stored(
                    id,
                    &format!("Person {id}"),
                    &format!("p{id}@example.org"),
                    false,
                    0,
                    None,
                )
            })
            .collect()
    };
    assert_eq!(order(many(), "", 3).len(), 3);
    assert_eq!(order(many(), "", 0).len(), 500);
    assert_eq!(order(many(), "", 10_000).len(), 500);
}

// ---------------------------------------------------------------- commands

fn rig() -> Rig {
    Rig::new(server())
}

fn fields(name: &str, address: &str) -> ContactFields {
    ContactFields {
        name: name.to_owned(),
        emails: vec![ContactEmail {
            address: address.to_owned(),
            label: None,
        }],
        ..ContactFields::default()
    }
}

fn contacts(rig: &Rig) -> Vec<Contact> {
    search(rig, "")
}

fn search(rig: &Rig, text: &str) -> Vec<Contact> {
    let response = rig.engine.query(Query::Contacts {
        search: text.to_owned(),
        limit: 0,
    });
    let Ok(Response::Contacts(found)) = response else {
        panic!("not contacts");
    };
    found
}

fn names(found: &[Contact]) -> Vec<&str> {
    found
        .iter()
        .map(|contact| contact.fields.name.as_str())
        .collect()
}

fn named(rig: &Rig, name: &str) -> Contact {
    contacts(rig)
        .into_iter()
        .find(|contact| contact.fields.name == name)
        .unwrap_or_else(|| panic!("no contact {name}"))
}

fn add(rig: &Rig, name: &str, address: &str) -> Contact {
    rig.engine
        .execute(Command::AddContact {
            fields: fields(name, address),
            account: None,
        })
        .unwrap();
    named(rig, name)
}

#[test]
fn contacts_are_added_found_edited_and_removed() {
    let rig = rig();
    let ada = add(&rig, "Ada Lovelace", "ada@example.org");
    let grace = add(&rig, "Grace Hopper", "grace@example.org");
    assert!(rig.drain().contains(&Event::ContactsChanged));
    assert_eq!(names(&search(&rig, "gra")), ["Grace Hopper"]);
    assert_eq!(names(&search(&rig, "love")), ["Ada Lovelace"]);

    rig.engine
        .execute(Command::UpdateContact {
            id: grace.id,
            fields: fields("Grace Brewster Hopper", "grace@example.org"),
        })
        .unwrap();
    let Ok(Response::Contact(updated)) = rig.engine.query(Query::Contact { id: grace.id }) else {
        panic!("not a contact");
    };
    assert_eq!(updated.fields.name, "Grace Brewster Hopper");
    assert_eq!(updated.uid, grace.uid);

    rig.engine
        .execute(Command::RemoveContact { id: ada.id })
        .unwrap();
    assert_eq!(names(&contacts(&rig)), ["Grace Brewster Hopper"]);
    assert!(matches!(
        rig.engine.query(Query::Contact { id: ada.id }),
        Err(Error::ContactNotFound(id)) if id == ada.id
    ));
    assert!(matches!(
        rig.engine.execute(Command::RemoveContact { id: ada.id }),
        Err(Error::ContactNotFound(_))
    ));
}

#[test]
fn a_contact_needs_a_name_or_an_address_and_a_real_one() {
    let rig = rig();
    let add = |fields| {
        rig.engine.execute(Command::AddContact {
            fields,
            account: None,
        })
    };
    assert!(matches!(
        add(ContactFields::default()),
        Err(Error::InvalidContact(_))
    ));
    assert!(matches!(
        add(fields("Ada", "not an address")),
        Err(Error::InvalidContact(_))
    ));
    // A name alone does; an address repeated in another case is kept once.
    add(ContactFields {
        name: "Ada".to_owned(),
        emails: vec![
            ContactEmail {
                address: "ada@example.org".to_owned(),
                label: Some(" WORK ".to_owned()),
            },
            ContactEmail {
                address: "ADA@example.org".to_owned(),
                label: None,
            },
        ],
        ..ContactFields::default()
    })
    .unwrap();
    let ada = named(&rig, "Ada");
    assert_eq!(
        ada.fields.emails,
        [ContactEmail {
            address: "ada@example.org".to_owned(),
            label: Some("work".to_owned()),
        }]
    );
    assert!(
        add(ContactFields {
            name: "Only a name".to_owned(),
            ..ContactFields::default()
        })
        .is_ok()
    );
}

const IMPORTED: &str = "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:u1\r\nFN:Ada\r\nEMAIL:ada@example.com\r\n\
PHOTO;ENCODING=b:AAAA\r\nX-KEEP:yes\r\nEND:VCARD\r\n\
BEGIN:VCARD\r\nVERSION:4.0\r\nUID:u2\r\nFN:Bob\r\nEMAIL:bob@example.com\r\nEND:VCARD\r\n";

fn import(rig: &Rig, text: &str) -> Result<(), Error> {
    rig.engine.execute(Command::ImportVcard {
        data: Bytes(text.as_bytes().to_vec()),
    })
}

fn exported(response: Response) -> String {
    match response {
        Response::ExportVcard(bytes) => String::from_utf8(bytes.0).unwrap(),
        response => panic!("unexpected response: {response:?}"),
    }
}

fn export(rig: &Rig, ids: Vec<ContactId>) -> Result<String, Error> {
    rig.engine.query(Query::ExportVcard { ids }).map(exported)
}

fn groups(rig: &Rig) -> Vec<ContactGroup> {
    let Ok(Response::ContactGroups(groups)) = rig.engine.query(Query::ContactGroups) else {
        panic!("not contact groups");
    };
    groups
}

#[test]
fn local_groups_can_be_edited_exported_and_imported_with_their_members() {
    let rig = rig();
    let ada = add(&rig, "Ada", "ada@example.org");
    let grace = add(&rig, "Grace", "grace@example.org");
    rig.engine
        .execute(Command::AddContactGroup {
            name: "Friends".to_owned(),
            members: vec![ada.id, ada.id],
            account: None,
        })
        .unwrap();
    let group = groups(&rig).remove(0);
    assert_eq!(group.members, [ada.id]);
    for command in [
        Command::RenameContactGroup {
            id: group.id,
            name: "Colleagues".to_owned(),
        },
        Command::AddContactGroupMembers {
            id: group.id,
            members: vec![grace.id],
        },
        Command::RemoveContactGroupMembers {
            id: group.id,
            members: vec![ada.id],
        },
    ] {
        rig.engine.execute(command).unwrap();
    }
    assert_eq!(groups(&rig).remove(0).members, [grace.id]);
    let text = export(&rig, Vec::new()).unwrap();
    let copy = Rig::new(server());
    import(&copy, &text).unwrap();
    let copied = groups(&copy).remove(0);
    assert_eq!(copied.name, "Colleagues");
    assert_eq!(copied.members, [named(&copy, "Grace").id]);
    rig.engine
        .execute(Command::RemoveContactGroup { id: group.id })
        .unwrap();
    assert!(groups(&rig).is_empty());
    assert_eq!(names(&contacts(&rig)), ["Ada", "Grace"]);
}

#[test]
fn imported_cards_come_back_out_with_what_the_address_book_does_not_model() {
    let rig = rig();
    import(&rig, IMPORTED).unwrap();
    assert_eq!(names(&contacts(&rig)), ["Ada", "Bob"]);
    let all = export(&rig, Vec::new()).unwrap();
    assert!(all.contains("UID:u1"), "{all}");
    assert!(all.contains("PHOTO;ENCODING=b:AAAA"), "{all}");
    assert!(all.contains("X-KEEP:yes"), "{all}");
    assert!(all.contains("UID:u2"), "{all}");

    // A card with a known UID replaces that contact instead of adding one.
    import(
        &rig,
        "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:u1\r\nFN:Ada L\r\nEMAIL:ada@example.com\r\nEND:VCARD\r\n",
    )
    .unwrap();
    assert_eq!(names(&contacts(&rig)), ["Ada L", "Bob"]);
    let bob = named(&rig, "Bob").id;
    let only_bob = export(&rig, vec![bob]).unwrap();
    assert!(
        only_bob.contains("FN:Bob") && !only_bob.contains("Ada"),
        "{only_bob}"
    );
    assert!(matches!(
        export(&rig, vec![ContactId::new(99)]),
        Err(Error::ContactNotFound(_))
    ));
}

#[test]
fn a_21_import_decodes_unencoded_legacy_text_and_exports_utf8() {
    let rig = rig();
    rig.engine
        .execute(Command::ImportVcard {
            data: Bytes(
                b"BEGIN:VCARD\r\nVERSION:2.1\r\nUID:zoe\r\n\
            FN;CHARSET=ISO-8859-1:Zo\xeb\r\nTITLE:Engineer\r\nCATEGORIES:Friends\r\nEND:VCARD\r\n"
                    .to_vec(),
            ),
        })
        .unwrap();
    let zoe = named(&rig, "Zoë");
    assert_eq!(zoe.fields.title, "Engineer");
    assert_eq!(zoe.fields.categories, ["Friends"]);
    let text = export(&rig, vec![zoe.id]).unwrap();
    assert!(text.contains("VERSION:3.0\r\n"));
    assert!(text.contains("FN:Zoë\r\n"));
    let copy = Rig::new(server());
    import(&copy, &text).unwrap();
    assert_eq!(named(&copy, "Zoë").fields, zoe.fields);
}

#[test]
fn a_file_without_a_contact_is_refused_and_changes_nothing() {
    let rig = rig();
    assert!(matches!(
        import(&rig, "just some text"),
        Err(Error::InvalidContact(_))
    ));
    assert!(matches!(
        import(&rig, "BEGIN:VCARD\r\nVERSION:3.0\r\nFN:Never ends\r\n"),
        Err(Error::InvalidContact(_))
    ));
    assert!(matches!(
        rig.engine.execute(Command::ImportVcard {
            data: Bytes(vec![0xff, 0xfe])
        }),
        Err(Error::InvalidContact(_))
    ));
    assert!(contacts(&rig).is_empty());
}

#[test]
fn editing_a_collected_contact_saves_it() {
    let rig = rig();
    let storage = rig.fx.storage.clone();
    let mut storage = storage;
    let collected = StoredContact {
        contact: Contact {
            id: ContactId::new(0),
            fields: fields("", "bob@example.org"),
            uid: "urn:uuid:c".to_owned(),
            collected: true,
            uses: 4,
            last_used: Some(NOW),
            source: None,
        },
        link: None,
        vcard: None,
        members: None,
        state: ContactState::Clean,
    };
    let id = storage.insert_contact(&collected).unwrap();
    assert!(contacts(&rig)[0].collected);
    rig.engine
        .execute(Command::UpdateContact {
            id,
            fields: fields("Bob", "bob@example.org"),
        })
        .unwrap();
    let bob = named(&rig, "Bob");
    assert!(!bob.collected);
    assert_eq!(bob.uses, 4);
    // Adding the same person again folds the collected contact into it.
    let mut again = collected;
    again.contact.fields = fields("", "carol@example.org");
    again.contact.uses = 2;
    storage.insert_contact(&again).unwrap();
    add(&rig, "Carol", "CAROL@example.org");
    let carol = contacts(&rig)
        .into_iter()
        .filter(|contact| {
            contact
                .fields
                .emails
                .iter()
                .any(|e| e.address.eq_ignore_ascii_case("carol@example.org"))
        })
        .collect::<Vec<_>>();
    assert_eq!(names(&carol), ["Carol"]);
    assert_eq!(carol[0].uses, 2);
}

// ----------------------------------------------------------------- settings

fn dav_settings() -> CardDavSettings {
    CardDavSettings {
        url: "http://127.0.0.1/dav/".to_owned(),
        username: None,
    }
}

fn set_dav(
    rig: &Rig,
    settings: Option<CardDavSettings>,
    password: Option<&str>,
) -> Result<(), Error> {
    rig.engine.execute(Command::SetCardDav {
        account: rig.account,
        settings,
        password: password.map(str::to_owned),
    })
}

/// A CardDAV server with one book, which wants a password of its own.
fn dav(rig: &Rig) {
    rig.fx.addressbook.add_book(BOOK, "Contacts");
    rig.fx
        .addressbook
        .require_login("ada@example.com", "dav password");
    set_dav(rig, Some(dav_settings()), Some("dav password")).unwrap();
}

fn card(uid: &str, name: &str, address: &str) -> String {
    format!(
        "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:{uid}\r\nFN:{name}\r\nEMAIL:{address}\r\nX-KEEP:yes\r\nEND:VCARD\r\n"
    )
}

fn href(name: &str) -> String {
    format!("{BOOK}{name}.vcf")
}

fn sync(rig: &Rig) {
    rig.engine
        .execute(Command::SyncContacts {
            account: rig.account,
        })
        .unwrap();
}

fn state_of(rig: &Rig, id: ContactId) -> Option<StoredContact> {
    use crate::Storage as _;
    rig.fx.storage.contact(id).unwrap()
}

#[test]
fn a_card_dav_server_needs_a_safe_address_and_the_settings_are_kept_and_forgotten() {
    let rig = rig();
    for url in [
        "http://dav.example.com/",
        "ftp://dav.example.com/",
        "dav.example.com",
        "",
    ] {
        let settings = CardDavSettings {
            url: url.to_owned(),
            username: None,
        };
        assert!(
            matches!(
                set_dav(&rig, Some(settings), None),
                Err(Error::InvalidContact(_))
            ),
            "{url}"
        );
    }
    assert!(matches!(
        set_dav(&rig, Some(dav_settings()), Some("")),
        Err(Error::EmptyPassword)
    ));
    assert!(matches!(
        set_dav(&rig, None, Some("x")),
        Err(Error::InvalidContact(_))
    ));

    rig.drain();
    set_dav(&rig, Some(dav_settings()), Some("dav password")).unwrap();
    let Ok(Response::CardDav(kept)) = rig.engine.query(Query::CardDav {
        account: rig.account,
    }) else {
        panic!("not settings");
    };
    assert_eq!(kept, Some(dav_settings()));
    assert!(rig.drain().iter().any(|event| matches!(
        event,
        Event::CardDavChanged {
            settings: Some(_),
            ..
        }
    )));
    let slot = SecretSlot::CardDavPassword(rig.account);
    assert_eq!(
        rig.fx.secrets.get(slot).unwrap().as_deref(),
        Some("dav password")
    );

    set_dav(&rig, None, None).unwrap();
    let Ok(Response::CardDav(kept)) = rig.engine.query(Query::CardDav {
        account: rig.account,
    }) else {
        panic!("not settings");
    };
    assert_eq!(kept, None);
    assert_eq!(rig.fx.secrets.get(slot).unwrap(), None);
}

#[test]
fn an_account_without_a_server_has_nothing_to_sync() {
    let rig = rig();
    assert!(matches!(
        rig.engine.execute(Command::SyncContacts {
            account: rig.account
        }),
        Err(Error::InvalidContact(_))
    ));
    assert!(matches!(
        rig.engine.execute(Command::AddContact {
            fields: fields("Ada", "ada@example.org"),
            account: Some(rig.account),
        }),
        Err(Error::InvalidContact(_))
    ));
}

// --------------------------------------------------------------------- sync

#[test]
fn carddav_sync_reads_updates_creates_and_removes_independent_group_cards() {
    let rig = rig();
    dav(&rig);
    rig.fx
        .addressbook
        .put(BOOK, &href("a"), &card("ua", "Ada", "ada@example.org"));
    rig.fx.addressbook.put(
        BOOK,
        &href("g"),
        "BEGIN:VCARD\nVERSION:3.0\nUID:ug\n\
        FN:Friends\nX-ADDRESSBOOKSERVER-KIND:group\nX-ADDRESSBOOKSERVER-MEMBER:urn:uuid:ua\n\
        X-KEEP:yes\nEND:VCARD\n",
    );
    sync(&rig);
    let ada = named(&rig, "Ada");
    let imported = groups(&rig).remove(0);
    assert_eq!(imported.members, [ada.id]);
    rig.engine
        .execute(Command::RenameContactGroup {
            id: imported.id,
            name: "Old Friends".to_owned(),
        })
        .unwrap();
    rig.engine
        .execute(Command::AddContactGroup {
            name: "Team".to_owned(),
            members: vec![ada.id],
            account: Some(rig.account),
        })
        .unwrap();
    sync(&rig);
    let (_, updated) = rig.fx.addressbook.card(BOOK, &href("g")).unwrap();
    assert!(updated.contains("FN:Old Friends\r\n"));
    assert!(updated.contains("X-ADDRESSBOOKSERVER-MEMBER:urn:uuid:ua\r\n"));
    assert!(updated.contains("X-KEEP:yes\r\n"));
    let created = groups(&rig)
        .into_iter()
        .find(|group| group.name == "Team")
        .unwrap();
    let link = state_of(&rig, created.id).unwrap().link.unwrap();
    let (_, uploaded) = rig.fx.addressbook.card(BOOK, &link.href).unwrap();
    assert!(uploaded.contains("KIND:group\r\n"));
    assert!(uploaded.contains("MEMBER:urn:uuid:ua\r\n"));
    rig.engine
        .execute(Command::RemoveContactGroup { id: imported.id })
        .unwrap();
    sync(&rig);
    assert!(rig.fx.addressbook.card(BOOK, &href("g")).is_none());
    assert_eq!(names(&contacts(&rig)), ["Ada"]);
}

#[test]
fn the_first_sync_reads_every_card_and_the_next_reads_nothing() {
    let rig = rig();
    dav(&rig);
    rig.fx
        .addressbook
        .put(BOOK, &href("a"), &card("ua", "Ada", "ada@example.org"));
    rig.fx
        .addressbook
        .put(BOOK, &href("g"), &card("ug", "Grace", "grace@example.org"));
    rig.drain();
    sync(&rig);
    let found = contacts(&rig);
    assert_eq!(names(&found), ["Ada", "Grace"]);
    assert!(found.iter().all(|contact| !contact.collected));
    assert_eq!(
        found[0].source,
        Some(ContactSource {
            account: rig.account,
            addressbook: "Contacts".to_owned(),
        })
    );
    assert!(rig.drain().contains(&Event::ContactsChanged));
    // The account's login name signs in, with the server's own password.
    assert_eq!(
        rig.fx.addressbook.sessions(),
        [(
            "http://127.0.0.1/dav/".to_owned(),
            "ada@example.com".to_owned()
        )]
    );

    rig.fx.addressbook.clear_log();
    sync(&rig);
    assert_eq!(rig.fx.addressbook.log(), [format!("changes {BOOK}")]);
}

#[test]
fn a_later_sync_applies_only_what_was_added_changed_and_removed() {
    let rig = rig();
    dav(&rig);
    for (name, uid, person, address) in [
        ("a", "ua", "Ada", "ada@example.org"),
        ("b", "ub", "Bea", "bea@example.org"),
        ("c", "uc", "Cy", "cy@example.org"),
    ] {
        rig.fx
            .addressbook
            .put(BOOK, &href(name), &card(uid, person, address));
    }
    sync(&rig);
    rig.fx.addressbook.clear_log();
    rig.fx
        .addressbook
        .put(BOOK, &href("a"), &card("ua", "Ada King", "ada@example.org"));
    rig.fx.addressbook.remove(BOOK, &href("b"));
    rig.fx
        .addressbook
        .put(BOOK, &href("d"), &card("ud", "Dee", "dee@example.org"));
    sync(&rig);
    assert_eq!(names(&contacts(&rig)), ["Ada King", "Cy", "Dee"]);
    assert_eq!(
        rig.fx.addressbook.log(),
        [
            format!("changes {BOOK}"),
            format!("fetch {}", href("a")),
            format!("fetch {}", href("d"))
        ]
    );
}

#[test]
fn an_edit_is_uploaded_against_the_version_it_was_made_on_and_keeps_the_other_properties() {
    let rig = rig();
    dav(&rig);
    rig.fx.addressbook.put(
        BOOK,
        &href("a"),
        &card("ua", "Ada", "ada@example.org")
            .replace("END:VCARD", "TITLE:Programmer\r\nBDAY:--12-10\r\nEND:VCARD"),
    );
    sync(&rig);
    let ada = named(&rig, "Ada");
    assert_eq!(ada.fields.title, "Programmer");
    assert_eq!(
        ada.fields.birthday,
        Some(ContactDate {
            year: None,
            month: 12,
            day: 10
        })
    );
    let mut fields = ada.fields;
    fields.name = "Ada Lovelace".to_owned();
    fields.title = "Mathematician".to_owned();
    rig.engine
        .execute(Command::UpdateContact { id: ada.id, fields })
        .unwrap();
    assert_eq!(
        state_of(&rig, ada.id).unwrap().state,
        ContactState::Modified
    );
    rig.fx.addressbook.clear_log();
    sync(&rig);
    let (etag, text) = rig.fx.addressbook.card(BOOK, &href("a")).unwrap();
    assert!(text.contains("FN:Ada Lovelace"), "{text}");
    assert!(text.contains("X-KEEP:yes"), "{text}");
    assert!(text.contains("TITLE:Mathematician\r\n"), "{text}");
    assert!(text.contains("BDAY:--12-10\r\n"), "{text}");
    assert_eq!(
        rig.fx.addressbook.log(),
        [
            format!("put {} match \"1\"", href("a")),
            format!("changes {BOOK}")
        ]
    );
    let after = state_of(&rig, ada.id).unwrap();
    assert_eq!(after.state, ContactState::Clean);
    assert_eq!(after.link.unwrap().etag.as_deref(), Some(etag.as_str()));
    // Nothing is read back or written again.
    rig.fx.addressbook.clear_log();
    sync(&rig);
    assert_eq!(rig.fx.addressbook.log(), [format!("changes {BOOK}")]);
}

#[test]
fn a_contact_made_for_the_account_is_created_in_its_first_address_book() {
    let rig = rig();
    dav(&rig);
    sync(&rig);
    rig.engine
        .execute(Command::AddContact {
            fields: fields("Grace", "grace@example.org"),
            account: Some(rig.account),
        })
        .unwrap();
    let grace = named(&rig, "Grace");
    assert_eq!(
        state_of(&rig, grace.id).unwrap().state,
        ContactState::Created
    );
    rig.fx.addressbook.clear_log();
    sync(&rig);
    assert_eq!(rig.fx.addressbook.count(BOOK), 1);
    let log = rig.fx.addressbook.log();
    assert!(
        log[0].starts_with(&format!("put {BOOK}")) && log[0].ends_with(".vcf create"),
        "{log:?}"
    );
    let kept = state_of(&rig, grace.id).unwrap();
    assert_eq!(kept.state, ContactState::Clean);
    assert!(kept.link.is_some());
    assert_eq!(named(&rig, "Grace").source.unwrap().addressbook, "Contacts");
}

#[test]
fn a_card_changed_on_the_server_meanwhile_wins_over_the_edit() {
    let rig = rig();
    dav(&rig);
    rig.fx
        .addressbook
        .put(BOOK, &href("a"), &card("ua", "Ada", "ada@example.org"));
    sync(&rig);
    let ada = named(&rig, "Ada");
    rig.engine
        .execute(Command::UpdateContact {
            id: ada.id,
            fields: fields("Ada Local", "ada@example.org"),
        })
        .unwrap();
    rig.fx.addressbook.put(
        BOOK,
        &href("a"),
        &card("ua", "Ada Server", "ada@example.org"),
    );
    rig.fx.addressbook.clear_log();
    sync(&rig);
    // The upload was refused (412), the card read again.
    assert_eq!(
        rig.fx.addressbook.log(),
        [
            format!("put {} match \"1\"", href("a")),
            format!("fetch {}", href("a")),
            format!("changes {BOOK}")
        ]
    );
    assert_eq!(names(&contacts(&rig)), ["Ada Server"]);
    let kept = state_of(&rig, ada.id).unwrap();
    assert_eq!(kept.state, ContactState::Clean);
    assert_eq!(kept.link.unwrap().etag.as_deref(), Some("\"2\""));
    let (_, text) = rig.fx.addressbook.card(BOOK, &href("a")).unwrap();
    assert!(text.contains("Ada Server"), "{text}");
}

#[test]
fn a_removal_is_hidden_at_once_and_reaches_the_server_at_the_next_sync() {
    let rig = rig();
    dav(&rig);
    rig.fx
        .addressbook
        .put(BOOK, &href("a"), &card("ua", "Ada", "ada@example.org"));
    rig.fx
        .addressbook
        .put(BOOK, &href("b"), &card("ub", "Bea", "bea@example.org"));
    sync(&rig);
    let ada = named(&rig, "Ada");
    rig.engine
        .execute(Command::RemoveContact { id: ada.id })
        .unwrap();
    assert_eq!(names(&contacts(&rig)), ["Bea"]);
    assert_eq!(state_of(&rig, ada.id).unwrap().state, ContactState::Deleted);
    rig.fx.addressbook.clear_log();
    sync(&rig);
    assert_eq!(
        rig.fx.addressbook.log()[0],
        format!("delete {} \"1\"", href("a"))
    );
    assert_eq!(rig.fx.addressbook.count(BOOK), 1);
    assert!(state_of(&rig, ada.id).is_none());
    assert_eq!(names(&contacts(&rig)), ["Bea"]);
}

#[test]
fn a_removal_of_a_card_the_server_changed_is_undone() {
    let rig = rig();
    dav(&rig);
    rig.fx
        .addressbook
        .put(BOOK, &href("a"), &card("ua", "Ada", "ada@example.org"));
    sync(&rig);
    let ada = named(&rig, "Ada");
    rig.engine
        .execute(Command::RemoveContact { id: ada.id })
        .unwrap();
    rig.fx.addressbook.put(
        BOOK,
        &href("a"),
        &card("ua", "Ada Server", "ada@example.org"),
    );
    sync(&rig);
    assert_eq!(names(&contacts(&rig)), ["Ada Server"]);
    assert_eq!(rig.fx.addressbook.count(BOOK), 1);
}

#[test]
fn an_edit_of_a_card_removed_on_the_server_writes_it_again() {
    let rig = rig();
    dav(&rig);
    rig.fx
        .addressbook
        .put(BOOK, &href("a"), &card("ua", "Ada", "ada@example.org"));
    sync(&rig);
    let ada = named(&rig, "Ada");
    rig.engine
        .execute(Command::UpdateContact {
            id: ada.id,
            fields: fields("Ada Local", "ada@example.org"),
        })
        .unwrap();
    rig.fx.addressbook.remove(BOOK, &href("a"));
    sync(&rig);
    // The edit survives, waiting to be written.
    assert_eq!(names(&contacts(&rig)), ["Ada Local"]);
    assert_eq!(state_of(&rig, ada.id).unwrap().state, ContactState::Created);
    sync(&rig);
    assert_eq!(state_of(&rig, ada.id).unwrap().state, ContactState::Clean);
    assert_eq!(rig.fx.addressbook.count(BOOK), 1);
}

#[test]
fn a_server_that_cannot_tell_what_changed_is_read_whole_each_time() {
    let rig = rig();
    dav(&rig);
    rig.fx.addressbook.legacy();
    rig.fx
        .addressbook
        .put(BOOK, &href("a"), &card("ua", "Ada", "ada@example.org"));
    rig.fx
        .addressbook
        .put(BOOK, &href("b"), &card("ub", "Bea", "bea@example.org"));
    sync(&rig);
    assert_eq!(names(&contacts(&rig)), ["Ada", "Bea"]);
    // Nothing changed: its change tag says so.
    rig.fx.addressbook.clear_log();
    sync(&rig);
    assert_eq!(rig.fx.addressbook.log(), [format!("changes {BOOK}")]);
    // One card went away, one came: the cards that stayed are not read again.
    rig.fx.addressbook.remove(BOOK, &href("b"));
    rig.fx
        .addressbook
        .put(BOOK, &href("c"), &card("uc", "Cy", "cy@example.org"));
    rig.fx.addressbook.clear_log();
    sync(&rig);
    assert_eq!(names(&contacts(&rig)), ["Ada", "Cy"]);
    assert_eq!(
        rig.fx.addressbook.log(),
        [format!("changes {BOOK}"), format!("fetch {}", href("c"))]
    );
}

#[test]
fn an_upload_the_server_does_not_answer_with_a_version_is_read_back_once() {
    let rig = rig();
    dav(&rig);
    rig.fx.addressbook.silent_puts();
    rig.fx
        .addressbook
        .put(BOOK, &href("a"), &card("ua", "Ada", "ada@example.org"));
    sync(&rig);
    let ada = named(&rig, "Ada");
    rig.engine
        .execute(Command::UpdateContact {
            id: ada.id,
            fields: fields("Ada Lovelace", "ada@example.org"),
        })
        .unwrap();
    sync(&rig);
    assert_eq!(state_of(&rig, ada.id).unwrap().state, ContactState::Clean);
    assert_eq!(named(&rig, "Ada Lovelace").id, ada.id);
    rig.fx.addressbook.clear_log();
    sync(&rig);
    assert_eq!(rig.fx.addressbook.log(), [format!("changes {BOOK}")]);
}

#[test]
fn a_book_the_server_no_longer_lists_takes_its_contacts_with_it() {
    let rig = rig();
    dav(&rig);
    rig.fx
        .addressbook
        .put(BOOK, &href("a"), &card("ua", "Ada", "ada@example.org"));
    sync(&rig);
    add(&rig, "Local", "local@example.org");
    // Another server: what the old one held is not its.
    set_dav(
        &rig,
        Some(CardDavSettings {
            url: "http://127.0.0.1/other/".to_owned(),
            username: None,
        }),
        None,
    )
    .unwrap();
    assert_eq!(names(&contacts(&rig)), ["Local"]);
}

#[test]
fn the_account_rounds_sync_the_address_books_and_a_failing_server_does_not_fail_the_mail() {
    let rig = rig();
    dav(&rig);
    rig.fx
        .addressbook
        .put(BOOK, &href("a"), &card("ua", "Ada", "ada@example.org"));
    rig.sync();
    rig.until(|event| matches!(event, Event::ContactsChanged));
    assert_eq!(names(&contacts(&rig)), ["Ada"]);

    // The server is down: the round still ends idle.
    rig.fx.addressbook.set_down(true);
    rig.sync();
    assert_eq!(names(&contacts(&rig)), ["Ada"]);
}

#[test]
fn without_a_password_of_its_own_the_mail_login_signs_in() {
    let rig = rig();
    rig.fx.addressbook.add_book(BOOK, "Contacts");
    rig.fx
        .addressbook
        .require_login("ada@example.com", PASSWORD);
    rig.fx
        .addressbook
        .put(BOOK, &href("a"), &card("ua", "Ada", "ada@example.org"));
    set_dav(&rig, Some(dav_settings()), None).unwrap();
    sync(&rig);
    assert_eq!(names(&contacts(&rig)), ["Ada"]);
}

#[test]
fn a_refused_login_is_an_error_and_changes_nothing() {
    let rig = rig();
    rig.fx.addressbook.add_book(BOOK, "Contacts");
    rig.fx
        .addressbook
        .require_login("ada@example.com", "another password");
    set_dav(&rig, Some(dav_settings()), Some("dav password")).unwrap();
    let error = rig
        .engine
        .execute(Command::SyncContacts {
            account: rig.account,
        })
        .unwrap_err();
    assert!(
        matches!(&error, Error::Remote(remote) if remote.kind == RemoteErrorKind::Rejected),
        "{error:?}"
    );
}

// ------------------------------------------------- a mail server's own books

const MAIL_BOOK: &str = "b1/";
const SESSION_URL: &str = "https://mail.example.com/jmap";

/// Makes the rig's account a JMAP account whose server names the cards it
/// is sent itself.
fn jmap_account(rig: &Rig) {
    use crate::Storage as _;
    let settings = fluxmail_proto::ServerSettings::Jmap(fluxmail_proto::JmapSettings {
        session_url: SESSION_URL.to_owned(),
        username: "ada@example.com".to_owned(),
        auth: fluxmail_proto::Auth::Password,
        account_id: None,
    });
    rig.fx
        .storage
        .clone()
        .set_account_settings(rig.account, &settings)
        .unwrap()
        .unwrap();
    rig.fx.mail_book.require_login("ada@example.com", PASSWORD);
    rig.fx.mail_book.assign_hrefs();
}

/// [`jmap_account`] whose server keeps one address book, `Contacts`.
fn jmap_contacts(rig: &Rig) {
    jmap_account(rig);
    rig.fx.mail_book.add_book(MAIL_BOOK, "Contacts");
}

#[test]
fn a_mail_servers_address_book_fills_the_contacts_and_a_local_contact_goes_up_under_the_servers_name()
 {
    let rig = rig();
    jmap_contacts(&rig);
    rig.fx
        .mail_book
        .put(MAIL_BOOK, "b1/a", &card("ua", "Ada", "ada@example.org"));
    rig.drain();
    sync(&rig);

    let ada = named(&rig, "Ada");
    assert_eq!(
        ada.source,
        Some(ContactSource {
            account: rig.account,
            addressbook: "Contacts".to_owned(),
        })
    );
    assert!(rig.drain().contains(&Event::ContactsChanged));
    // The account's mail login signs in, at the session URL.
    assert_eq!(
        rig.fx.mail_book.sessions(),
        [(SESSION_URL.to_owned(), "ada@example.com".to_owned())]
    );

    rig.engine
        .execute(Command::AddContact {
            fields: fields("Grace", "grace@example.org"),
            account: Some(rig.account),
        })
        .unwrap();
    rig.fx.mail_book.clear_log();
    sync(&rig);
    let kept = state_of(&rig, named(&rig, "Grace").id).unwrap();
    assert_eq!(kept.state, ContactState::Clean);
    // The server chose the card's id: the engine keeps that, not its own.
    let link = kept.link.unwrap();
    assert!(link.href.starts_with("b1/srv"), "{}", link.href);
    assert!(!link.href.ends_with(".vcf"), "{}", link.href);
    let (_, uploaded) = rig.fx.mail_book.card(MAIL_BOOK, &link.href).unwrap();
    assert!(uploaded.contains("FN:Grace"), "{uploaded}");

    // An edit goes to the card by the name the server gave.
    rig.engine
        .execute(Command::UpdateContact {
            id: named(&rig, "Grace").id,
            fields: fields("Grace Hopper", "grace@example.org"),
        })
        .unwrap();
    rig.fx.mail_book.clear_log();
    sync(&rig);
    let log = rig.fx.mail_book.log();
    assert!(
        log[0].starts_with(&format!("put {} match", link.href)),
        "{log:?}"
    );
    let (_, edited) = rig.fx.mail_book.card(MAIL_BOOK, &link.href).unwrap();
    assert!(edited.contains("Grace Hopper"), "{edited}");

    // Nothing is written again.
    rig.fx.mail_book.clear_log();
    sync(&rig);
    assert_eq!(rig.fx.mail_book.log(), [format!("changes {MAIL_BOOK}")]);
}

#[test]
fn a_contact_removed_here_is_removed_from_the_mail_servers_address_book() {
    let rig = rig();
    jmap_contacts(&rig);
    rig.fx
        .mail_book
        .put(MAIL_BOOK, "b1/a", &card("ua", "Ada", "ada@example.org"));
    rig.fx
        .mail_book
        .put(MAIL_BOOK, "b1/b", &card("ub", "Bea", "bea@example.org"));
    sync(&rig);
    let ada = named(&rig, "Ada");
    rig.engine
        .execute(Command::RemoveContact { id: ada.id })
        .unwrap();
    rig.fx.mail_book.clear_log();
    sync(&rig);
    assert!(rig.fx.mail_book.log()[0].starts_with("delete b1/a"));
    assert_eq!(rig.fx.mail_book.count(MAIL_BOOK), 1);
    assert_eq!(names(&contacts(&rig)), ["Bea"]);
}

#[test]
fn a_mail_server_without_address_books_syncs_nothing_and_takes_no_contact() {
    let rig = rig();
    // A JMAP server without the contacts capability lists no book: the sync
    // ends without an error.
    jmap_account(&rig);
    sync(&rig);
    assert!(contacts(&rig).is_empty());
    let refused = rig.engine.execute(Command::AddContact {
        fields: fields("Grace", "grace@example.org"),
        account: Some(rig.account),
    });
    assert!(
        matches!(refused, Err(Error::InvalidContact(_))),
        "{refused:?}"
    );
}

// ----------------------------------------------------- a Graph account's books

/// The rig's account made a Graph account (`mailbox`: the shared mailbox it
/// opens) whose contacts the mail book serves, one book `Contacts`, with
/// the contacts token of a Microsoft grant. Graph names the cards it
/// creates itself.
fn graph_contacts(mailbox: Option<&str>) -> Rig {
    use crate::Storage as _;
    let fx = server();
    let book = fx.mail_book.clone();
    let rig = Rig::equipped(fx, |services| {
        services.graph = Box::new(MailBook(book));
        services.authorizer = Box::new(NativeGrant(
            OAuthProvider::Microsoft,
            TokenPurpose::GraphContacts,
        ));
    });
    rig.fx
        .secrets
        .set(SecretSlot::OAuthRefresh(rig.account), "microsoft\nrefresh")
        .unwrap();
    let settings = ServerSettings::Graph(GraphSettings {
        mailbox: mailbox.map(|address| EmailAddress::parse(address).unwrap()),
    });
    rig.fx
        .storage
        .clone()
        .set_account_settings(rig.account, &settings)
        .unwrap()
        .unwrap();
    rig.fx.mail_book.assign_hrefs();
    rig.fx.mail_book.add_book(MAIL_BOOK, "Contacts");
    rig
}

#[test]
fn a_graph_accounts_contacts_fill_the_address_book_and_local_changes_go_back() {
    let rig = graph_contacts(None);
    rig.fx
        .mail_book
        .put(MAIL_BOOK, "b1/a", &card("ua", "Ada", "ada@example.org"));
    rig.drain();
    sync(&rig);

    let ada = named(&rig, "Ada");
    assert_eq!(
        ada.source,
        Some(ContactSource {
            account: rig.account,
            addressbook: "Contacts".to_owned(),
        })
    );
    assert!(rig.drain().contains(&Event::ContactsChanged));
    // The signed-in person's own contacts: no mailbox is named.
    let sessions = rig.fx.mail_book.sessions();
    assert!(!sessions.is_empty());
    assert!(
        sessions
            .iter()
            .all(|(url, username)| url.is_empty() && username.is_empty()),
        "{sessions:?}"
    );

    // A contact made here goes up, and Graph's id is the name the engine
    // keeps for the card.
    rig.engine
        .execute(Command::AddContact {
            fields: fields("Grace", "grace@example.org"),
            account: Some(rig.account),
        })
        .unwrap();
    rig.fx.mail_book.clear_log();
    sync(&rig);
    let kept = state_of(&rig, named(&rig, "Grace").id).unwrap();
    assert_eq!(kept.state, ContactState::Clean);
    let link = kept.link.unwrap();
    assert!(link.href.starts_with("b1/srv"), "{}", link.href);
    let (_, uploaded) = rig.fx.mail_book.card(MAIL_BOOK, &link.href).unwrap();
    assert!(uploaded.contains("FN:Grace"), "{uploaded}");

    // An edit goes to the card by that id, with its version.
    rig.engine
        .execute(Command::UpdateContact {
            id: named(&rig, "Grace").id,
            fields: fields("Grace Hopper", "grace@example.org"),
        })
        .unwrap();
    rig.fx.mail_book.clear_log();
    sync(&rig);
    let log = rig.fx.mail_book.log();
    assert!(
        log[0].starts_with(&format!("put {} match", link.href)),
        "{log:?}"
    );
    let (_, edited) = rig.fx.mail_book.card(MAIL_BOOK, &link.href).unwrap();
    assert!(edited.contains("Grace Hopper"), "{edited}");

    // A removal goes to the card too.
    rig.engine
        .execute(Command::RemoveContact {
            id: named(&rig, "Grace Hopper").id,
        })
        .unwrap();
    rig.fx.mail_book.clear_log();
    sync(&rig);
    assert!(
        rig.fx.mail_book.log()[0].starts_with(&format!("delete {}", link.href)),
        "{:?}",
        rig.fx.mail_book.log()
    );
    assert_eq!(rig.fx.mail_book.count(MAIL_BOOK), 1);
    assert_eq!(names(&contacts(&rig)), ["Ada"]);
}

#[test]
fn a_graph_accounts_shared_mailbox_names_the_mailbox_whose_contacts_are_opened() {
    let rig = graph_contacts(Some("support@example.com"));
    rig.fx.mail_book.put(
        MAIL_BOOK,
        "b1/a",
        &card("ua", "Help Desk", "help@example.org"),
    );
    sync(&rig);

    assert_eq!(names(&contacts(&rig)), ["Help Desk"]);
    let sessions = rig.fx.mail_book.sessions();
    assert!(!sessions.is_empty());
    assert!(
        sessions
            .iter()
            .all(|(_, username)| username == "support@example.com"),
        "{sessions:?}"
    );
}

#[test]
fn a_graph_accounts_contacts_failing_leaves_its_mail_syncing() {
    let rig = graph_contacts(None);
    rig.fx.mail_book.set_down(true);
    let inbox = rig.mailbox("INBOX").id;

    rig.fx.server.deliver("INBOX", "First", unseen());
    rig.sync();
    let refused = rig.engine.execute(Command::SyncContacts {
        account: rig.account,
    });
    assert!(
        matches!(&refused, Err(Error::Remote(remote)) if remote.kind == RemoteErrorKind::Unreachable),
        "{refused:?}"
    );

    // The round after a failed contact sync still reads the mail, and the
    // contacts come once the server answers again.
    rig.fx.server.deliver("INBOX", "Second", unseen());
    rig.sync();
    let subjects: Vec<String> = rig
        .messages(inbox)
        .into_iter()
        .map(|message| message.subject)
        .collect();
    assert!(subjects.contains(&"First".to_owned()), "{subjects:?}");
    assert!(subjects.contains(&"Second".to_owned()), "{subjects:?}");
    rig.fx.mail_book.set_down(false);
    rig.fx
        .mail_book
        .put(MAIL_BOOK, "b1/a", &card("ua", "Ada", "ada@example.org"));
    sync(&rig);
    assert_eq!(names(&contacts(&rig)), ["Ada"]);
}

#[test]
fn a_graph_account_cannot_make_a_contact_group() {
    let rig = graph_contacts(None);
    let refused = rig.engine.execute(Command::AddContactGroup {
        name: "Team".to_owned(),
        members: Vec::new(),
        account: Some(rig.account),
    });
    assert!(
        matches!(&refused, Err(Error::Remote(remote)) if remote.kind == RemoteErrorKind::Unsupported),
        "{refused:?}"
    );
}
