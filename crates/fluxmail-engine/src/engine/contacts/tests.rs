mod merge;
mod review;
mod roster;

use std::ops::Deref;
use std::sync::mpsc;

use fluxmail_proto::{
    Bytes, CardDavSettings, Command, Contact, ContactEmail, ContactFields, ContactId, ContactPhone,
    ContactSource, EmailAddress, Event, Failure, FailureKind, GraphSettings, OAuthProvider, Query,
    Response, ServerSettings, SyncState,
};

use super::*;
use crate::driver::store::tests::NativeGrant;
use crate::engine::rig::{Rig, is_idle, server};
use crate::testing::{MailBook, PASSWORD, manual_sync, unseen};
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
    contact.contact.fields.department = Some("Advanced Research".to_owned());
    contact.contact.fields.phones = vec![ContactPhone {
        number: "+44 20 7946 0958".to_owned(),
        label: None,
    }];
    assert_eq!(order(vec![contact.clone()], "engines", 0), [1]);
    assert_eq!(order(vec![contact.clone()], "research", 0), [1]);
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

fn page(rig: &Rig, request: fluxmail_proto::ContactPageRequest) -> fluxmail_proto::ContactPage {
    let Response::ContactPage(page) = rig.engine.query(Query::ContactPage { request }).unwrap()
    else {
        panic!("not a contact page");
    };
    page
}

#[test]
fn contact_pages_filter_and_order_the_whole_book_before_slicing() {
    use fluxmail_proto::{ContactPageRequest, ContactScope, ContactSort};

    let rig = rig();
    let mut storage = rig.fx.storage.clone();
    for index in (0..=Engine::MAX_PAGE_SIZE).rev() {
        storage
            .insert_contact(&stored(
                0,
                &format!("Person {index:03}"),
                "person@example.org",
                false,
                0,
                None,
            ))
            .unwrap();
    }
    let collected = storage
        .insert_contact(&stored(
            0,
            "Before Everyone",
            "a@example.org",
            true,
            9,
            Some(NOW),
        ))
        .unwrap();
    let request = ContactPageRequest {
        limit: u32::MAX,
        ..Default::default()
    };
    let first = page(&rig, request.clone());
    assert_eq!(first.total, Engine::MAX_PAGE_SIZE + 1);
    assert_eq!(
        first.items.len(),
        usize::try_from(Engine::MAX_PAGE_SIZE).unwrap()
    );
    assert_eq!(first.items.first().unwrap().name, "Person 000");
    assert_eq!(first.items.last().unwrap().name, "Person 499");
    let next = page(
        &rig,
        ContactPageRequest {
            offset: Engine::MAX_PAGE_SIZE,
            ..request.clone()
        },
    );
    assert_eq!(next.total, first.total);
    assert_eq!(
        next.items
            .iter()
            .map(|row| row.name.as_str())
            .collect::<Vec<_>>(),
        ["Person 500"]
    );
    let past_end = page(
        &rig,
        ContactPageRequest {
            offset: first.total,
            ..request.clone()
        },
    );
    assert_eq!(past_end.total, first.total);
    assert!(past_end.items.is_empty());

    let all = page(
        &rig,
        ContactPageRequest {
            scope: ContactScope::All,
            sort: ContactSort::Frequency,
            limit: 1,
            ..request.clone()
        },
    );
    assert_eq!(all.total, first.total + 1);
    assert_eq!(all.items.first().unwrap().id, collected);
    let collected_page = page(
        &rig,
        ContactPageRequest {
            scope: ContactScope::Collected,
            ..request
        },
    );
    assert_eq!(collected_page.total, 1);
    assert_eq!(collected_page.items.first().unwrap().id, collected);
}

#[test]
fn contact_pages_match_names_by_accents_han_characters_pinyin_and_initials() {
    use fluxmail_proto::{ContactPageRequest, ContactSort};

    let rig = rig();
    let mut storage = rig.fx.storage.clone();
    for (name, address, uses) in [
        ("Maria José", "mj@example.org", 40),
        ("José", "j@example.org", 0),
        ("张小明", "z@example.org", 0),
    ] {
        storage
            .insert_contact(&stored(0, name, address, false, uses, Some(NOW)))
            .unwrap();
    }
    let names = |search: &str| {
        page(
            &rig,
            ContactPageRequest {
                search: search.to_owned(),
                sort: ContactSort::Relevance,
                ..Default::default()
            },
        )
        .items
        .into_iter()
        .map(|row| row.name)
        .collect::<Vec<_>>()
    };
    assert_eq!(names("JOSE"), ["José", "Maria José"]);
    assert_eq!(names("jose maria"), ["Maria José"]);
    for search in ["小明", "Zhāng xiao", "zhangxiaoming", "zxm"] {
        assert_eq!(names(search), ["张小明"], "search {search:?}");
    }
    assert!(names("zhang maria").is_empty());
}

#[test]
fn paged_group_scope_matches_normalized_member_uids_and_hides_deleted_cards() {
    use fluxmail_proto::{ContactPageRequest, ContactScope};

    let rig = rig();
    let mut storage = rig.fx.storage.clone();
    let mut member = stored(0, "Person", "member@example.org", false, 0, None);
    member.contact.uid = "URN:UUID:ABC".to_owned();
    let member = storage.insert_contact(&member).unwrap();
    let mut removed = stored(0, "Removed", "removed@example.org", false, 0, None);
    removed.contact.uid = "def".to_owned();
    removed.state = ContactState::Deleted;
    storage.insert_contact(&removed).unwrap();
    storage
        .insert_contact(&stored(0, "Other", "other@example.org", false, 0, None))
        .unwrap();
    let mut group = stored(0, "Book Club", "club@example.org", false, 0, None);
    group.members = Some(vec!["abc".to_owned(), "def".to_owned()]);
    let group = storage.insert_contact(&group).unwrap();

    let results = page(
        &rig,
        ContactPageRequest {
            scope: ContactScope::Group(group),
            ..Default::default()
        },
    );
    assert_eq!(results.total, 1);
    assert_eq!(results.items.first().unwrap().id, member);
}

#[test]
fn contact_address_lookup_returns_all_exact_cards_including_collected() {
    let rig = rig();
    let mut storage = rig.fx.storage.clone();
    let collected = storage
        .insert_contact(&stored(
            0,
            "Collected",
            "person@example.org",
            true,
            5,
            Some(NOW),
        ))
        .unwrap();
    let first = storage
        .insert_contact(&stored(0, "First", "PERSON@example.org", false, 0, None))
        .unwrap();
    let mut second = stored(0, "Second", "other@example.org", false, 0, None);
    second.contact.fields.emails.push(ContactEmail {
        address: "person@example.org".to_owned(),
        label: Some("work".to_owned()),
    });
    let second = storage.insert_contact(&second).unwrap();
    storage
        .insert_contact(&stored(
            0,
            "Substring",
            "notperson@example.org",
            false,
            0,
            None,
        ))
        .unwrap();
    let mut removed = stored(0, "Removed", "person@example.org", false, 0, None);
    removed.state = ContactState::Deleted;
    storage.insert_contact(&removed).unwrap();

    let Response::ContactsByEmail(found) = rig
        .engine
        .query(Query::ContactsByEmail {
            address: " Person@Example.ORG ".to_owned(),
        })
        .unwrap()
    else {
        panic!("not a contact match");
    };
    assert_eq!(
        found.iter().map(|contact| contact.id).collect::<Vec<_>>(),
        [first, second, collected],
    );
}

#[test]
fn duplicate_pages_match_entire_saved_addresses_before_search_and_pagination() {
    use fluxmail_proto::{ContactPageRequest, ContactScope};

    let rig = rig();
    let mut storage = rig.fx.storage.clone();
    let mut ada = stored(1, "Ada", "own@example.org", false, 0, None);
    ada.contact.fields.emails.push(ContactEmail {
        address: "  Shared@EXAMPLE.org  ".to_owned(),
        label: Some("work".to_owned()),
    });
    let ada = storage.insert_contact(&ada).unwrap();
    let bea = storage
        .insert_contact(&stored(2, "Bea", "shared@example.org", false, 0, None))
        .unwrap();
    let mut repeated = stored(3, "Repeated", "solo@example.org", false, 0, None);
    repeated.contact.fields.emails.push(ContactEmail {
        address: "SOLO@example.org".to_owned(),
        label: None,
    });
    let mut deleted = stored(4, "Deleted", "own@example.org", false, 0, None);
    deleted.state = ContactState::Deleted;
    for row in [
        repeated,
        deleted,
        stored(5, "Collected", "own@example.org", true, 0, None),
        stored(6, "Substring", "notshared@example.org", false, 0, None),
        stored(7, "Tag", "shared+tag@example.org", false, 0, None),
        stored(8, "First name only", "", false, 0, None),
        stored(9, "Second name only", "", false, 0, None),
    ] {
        storage.insert_contact(&row).unwrap();
    }
    let request = ContactPageRequest {
        scope: ContactScope::Duplicates,
        limit: 1,
        ..Default::default()
    };
    let first = page(&rig, request.clone());
    assert_eq!(first.total, 2);
    assert_eq!(first.items.first().unwrap().id, ada);
    assert_eq!(first.duplicate_addresses, [vec!["Shared@EXAMPLE.org"]]);
    let next = page(
        &rig,
        ContactPageRequest {
            offset: 1,
            ..request.clone()
        },
    );
    assert_eq!(next.items.first().unwrap().id, bea);
    assert_eq!(next.duplicate_addresses, [vec!["shared@example.org"]]);
    let searched = page(
        &rig,
        ContactPageRequest {
            search: "Ada".into(),
            ..request.clone()
        },
    );
    assert_eq!(searched.total, 1);
    assert_eq!(searched.duplicate_addresses, first.duplicate_addresses);

    let exact = ContactPageRequest {
        scope: ContactScope::SharedAddress {
            contact: ada,
            address: "  SHARED@example.ORG ".into(),
        },
        ..Default::default()
    };
    assert_eq!(page(&rig, exact.clone()).total, 2);
    assert!(
        page(&rig, Default::default())
            .duplicate_addresses
            .is_empty()
    );
    assert!(storage.delete_contact(ada).unwrap());
    assert_eq!(page(&rig, exact).total, 0);
    assert_eq!(page(&rig, request).total, 0);
}

#[test]
fn team_pages_distinguish_physical_books_and_filter_titles_before_paging() {
    use fluxmail_proto::{ContactPageRequest, ContactScope};

    let rig = rig();
    let mut storage = rig.fx.storage.clone();
    let mut insert = |number,
                      name,
                      organization: &str,
                      unit: &str,
                      title: &str,
                      source: Option<(AccountId, &str)>| {
        let mut person = stored(number, name, "shared@example.org", false, 0, None);
        person.contact.fields.organization = organization.to_owned();
        person.contact.fields.department = Some(unit.to_owned());
        person.contact.fields.title = title.to_owned();
        if let Some((account, book)) = source {
            person.contact.source = Some(ContactSource {
                account,
                addressbook: "People".to_owned(),
            });
            person.link = (!book.is_empty()).then(|| crate::ContactLink {
                book: book.to_owned(),
                href: format!("{book}{number}.vcf"),
                etag: None,
            });
        }
        storage.insert_contact(&person).unwrap()
    };
    let book = Some((rig.account, "/private/one/"));
    let ada = insert(1, "Ada", "Acme", "Lab", "Sénior Scientist", book);
    let vera = insert(2, "Vera", "Acme", "Lab", "Senior Research Scientist", book);
    insert(3, "Senior Scientist", "Acme", "Lab", "Designer", book);
    insert(4, "Alan", "Acme", "Field", "Senior Scientist", book);
    insert(5, "Nancy", "Other", "Lab", "Senior Scientist", book);
    insert(6, "Local", "Acme", "Lab", "Senior Scientist", None);
    insert(
        7,
        "Elsewhere",
        "Acme",
        "Lab",
        "Senior Scientist",
        Some((rig.account, "/private/two/")),
    );
    insert(
        8,
        "Other account",
        "Acme",
        "Lab",
        "Senior Scientist",
        Some((AccountId::new(999), "/private/one/")),
    );
    insert(
        9,
        "Pending",
        "Acme",
        "Lab",
        "Senior Scientist",
        Some((rig.account, "")),
    );
    storage
        .insert_contact(&stored(10, "Collected", "ada@example.org", true, 0, None))
        .unwrap();
    let Response::ContactTeams(teams) = rig.engine.query(Query::ContactTeams).unwrap() else {
        panic!("missing team list")
    };
    assert_eq!(teams.len(), 6);
    assert!(!serde_json::to_string(&teams).unwrap().contains("/private/"));
    let team = teams.iter().find(|team| team.example == "Ada").unwrap();
    assert_eq!(team.count, 3);
    let scope = |book: &str, title: &str| ContactScope::Team {
        book: book.to_owned(),
        organization: Some("Acme".into()),
        department: Some("Lab".into()),
        title: title.to_owned(),
    };
    let request = ContactPageRequest {
        scope: scope(&team.book, "  Scientist SENIOR "),
        limit: 1,
        ..Default::default()
    };
    let first = page(&rig, request.clone());
    assert_eq!(first.total, 2);
    assert_eq!(first.items.first().unwrap().id, ada);
    let second = page(
        &rig,
        ContactPageRequest {
            offset: 1,
            ..request.clone()
        },
    );
    assert_eq!(second.items.first().unwrap().id, vera);
    assert_eq!(
        page(
            &rig,
            ContactPageRequest {
                search: "vera".into(),
                ..request
            }
        )
        .total,
        1
    );
    assert_eq!(
        page(
            &rig,
            ContactPageRequest {
                scope: scope("unknown", ""),
                ..Default::default()
            }
        )
        .total,
        0
    );
    let mut moved = state_of(&rig, ada).unwrap();
    moved.link.as_mut().unwrap().book = "/private/two/".to_owned();
    storage.update_contact(&moved).unwrap();
    assert!(matches!(
        rig.engine.query(Query::ContactRemovalReview { people: first.items }),
        Err(Error::ContactChanged(id)) if id == ada
    ));
}

#[test]
fn duplicate_addresses_never_cross_accounts_or_same_named_collections() {
    use fluxmail_proto::{ContactPageRequest, ContactScope};

    let rig = rig();
    let mut storage = rig.fx.storage.clone();
    let mut insert = |number, source: Option<(AccountId, Option<&str>)>| {
        let mut card = stored(
            number,
            &format!("Name {number}"),
            "shared@example.org",
            false,
            0,
            None,
        );
        if let Some((account, book)) = source {
            card.contact.source = Some(ContactSource {
                account,
                addressbook: "Contacts".to_owned(),
            });
            card.link = book.map(|book| crate::ContactLink {
                book: book.to_owned(),
                href: format!("{book}/{number}.vcf"),
                etag: None,
            });
        }
        storage.insert_contact(&card).unwrap()
    };
    let source = Some((rig.account, Some("/private/book-a/")));
    let remote = insert(1, source);
    let other_book = insert(2, Some((rig.account, Some("/private/book-b/"))));
    insert(3, Some((AccountId::new(999), Some("/private/book-a/"))));
    let local = insert(4, None);
    insert(5, Some((rig.account, None)));
    let duplicates = || {
        page(
            &rig,
            ContactPageRequest {
                scope: ContactScope::Duplicates,
                ..Default::default()
            },
        )
    };
    assert_eq!(duplicates().total, 0);
    let same_remote = insert(6, source);
    let same_local = insert(7, None);
    let all = duplicates();
    assert_eq!(all.total, 4);
    assert!(!serde_json::to_string(&all).unwrap().contains("/private/"));
    let exact = |contact| {
        page(
            &rig,
            ContactPageRequest {
                scope: ContactScope::SharedAddress {
                    contact,
                    address: "SHARED@example.org".to_owned(),
                },
                ..Default::default()
            },
        )
        .items
        .into_iter()
        .map(|row| row.id)
        .collect::<Vec<_>>()
    };
    assert_eq!(exact(remote), [remote, same_remote]);
    assert_eq!(exact(local), [local, same_local]);
    assert!(exact(other_book).is_empty());
}

#[test]
fn contact_account_choices_require_configured_mail_and_an_address_book() {
    let rig = rig();
    let mut storage = rig.fx.storage.clone();
    let choices = || {
        let Response::ContactAccounts(accounts) = rig.engine.query(Query::ContactAccounts).unwrap()
        else {
            panic!("not contact accounts");
        };
        accounts
    };
    let settings = dav_settings();
    let unconfigured = rig.fx.account("no-mail@example.org").id;
    storage.set_card_dav(unconfigured, Some(&settings)).unwrap();
    assert!(choices().is_empty());

    // CardDAV is a valid destination before its first discovery.
    storage.set_card_dav(rig.account, Some(&settings)).unwrap();
    assert_eq!(choices(), [rig.account]);
    storage.set_card_dav(rig.account, None).unwrap();

    // A mail provider that keeps contacts needs to have discovered a book.
    jmap_account(&rig);
    assert!(choices().is_empty());
    storage
        .put_address_book(&crate::StoredAddressBook {
            account: rig.account,
            href: MAIL_BOOK.to_owned(),
            name: "Contacts".to_owned(),
            state: crate::BookState::default(),
        })
        .unwrap();
    assert_eq!(choices(), [rig.account]);
}

// ---------------------------------------------------------------- commands

/// A rig whose worker waits in the middle of a round. A round syncs the
/// address books after it announced `Idle`, so once the test had set a
/// server up, an idle worker could still sync them at any moment.
struct Parked {
    rig: Rig,
    /// Holds the round until the rig is gone, or the test lets it go on.
    round: mpsc::Sender<()>,
}

impl Parked {
    /// Has the worker of `rig` start a second round, which waits before it
    /// lists the folders. That it started tells the first one is over. No
    /// address book sync is left from it either: `rig` has no server for
    /// them yet.
    fn new(rig: Rig) -> Self {
        let round = rig.fx.server.hold_next_list();
        rig.drain();
        rig.engine
            .execute(Command::Sync {
                account: Some(rig.account),
            })
            .unwrap();
        rig.until(|event| {
            matches!(event, Event::SyncStateChanged(sync) if sync.state == SyncState::Syncing)
        });
        Self { rig, round }
    }
}

impl Deref for Parked {
    type Target = Rig;

    fn deref(&self) -> &Rig {
        &self.rig
    }
}

fn rig() -> Parked {
    Parked::new(Rig::new(server()))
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
            group: None,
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
fn removing_several_contacts_skips_the_gone_and_tells_once() {
    let rig = rig();
    let ada = add(&rig, "Ada Lovelace", "ada@example.org");
    let grace = add(&rig, "Grace Hopper", "grace@example.org");
    let alan = add(&rig, "Alan Turing", "alan@example.org");
    rig.engine
        .execute(Command::RemoveContact { id: alan.id })
        .unwrap();
    rig.drain();

    rig.engine
        .execute(Command::RemoveContacts {
            ids: vec![ada.id, alan.id, grace.id],
        })
        .unwrap();
    assert!(contacts(&rig).is_empty());
    let events = rig.drain();
    assert_eq!(
        events
            .iter()
            .filter(|event| **event == Event::ContactsChanged)
            .count(),
        1
    );

    rig.engine
        .execute(Command::RemoveContacts { ids: vec![ada.id] })
        .unwrap();
    assert!(!rig.drain().contains(&Event::ContactsChanged));
}

fn removal_review(response: Response) -> Option<Vec<Bytes>> {
    match response {
        Response::ContactRemovalReview(versions) => Some(versions),
        _ => None,
    }
}

#[test]
fn checked_bulk_removal_checks_every_card_before_mutating_memberships() {
    let rig = rig();
    let ada = add(&rig, "Ada", "ada@example.org");
    let grace = add(&rig, "Grace", "grace@example.org");
    rig.engine
        .execute(Command::AddContactGroup {
            name: "Team".to_owned(),
            members: vec![ada.id, grace.id],
            account: None,
        })
        .unwrap();
    let people = page(&rig, Default::default()).items;
    let review = || {
        rig.engine.query(Query::ContactRemovalReview {
            people: people.clone(),
        })
    };
    let expected = removal_review(review().unwrap()).unwrap();
    assert_eq!(expected.len(), 2);
    let delete = || {
        rig.engine.execute(Command::RemoveContactsChecked {
            people: people.clone(),
            expected: expected.clone(),
        })
    };
    let mut changed = state_of(&rig, grace.id).unwrap();
    changed.contact.fields.notes = "Added during the confirmation".to_owned();
    rig.fx.storage.clone().update_contact(&changed).unwrap();
    rig.drain();
    assert!(matches!(delete(), Err(Error::ContactChanged(id)) if id == grace.id));
    assert_eq!(named(&rig, "Ada"), ada);
    assert_eq!(state_of(&rig, grace.id), Some(changed.clone()));
    assert_eq!(groups(&rig).remove(0).members, [ada.id, grace.id]);
    assert!(!rig.drain().contains(&Event::ContactsChanged));

    changed.contact.fields = grace.fields;
    changed.contact.collected = true;
    rig.fx.storage.clone().update_contact(&changed).unwrap();
    assert!(matches!(review(), Err(Error::ContactChanged(id)) if id == grace.id));
    assert!(matches!(delete(), Err(Error::ContactChanged(id)) if id == grace.id));
    rig.engine
        .execute(Command::RemoveContact { id: grace.id })
        .unwrap();
    assert!(matches!(delete(), Err(Error::ContactChanged(id)) if id == grace.id));
    assert_eq!(named(&rig, "Ada"), ada);
}

#[test]
fn checked_bulk_removal_is_order_independent_and_ignores_usage_changes() {
    let rig = rig();
    let ada = add(&rig, "Ada", "ada@example.org");
    add(&rig, "Grace", "grace@example.org");
    let mut people = page(&rig, Default::default()).items;
    let expected = removal_review(
        rig.engine
            .query(Query::ContactRemovalReview {
                people: people.clone(),
            })
            .unwrap(),
    )
    .unwrap();
    let mut updated = state_of(&rig, ada.id).unwrap();
    updated.contact.uses += 1;
    updated.contact.last_used = Some(NOW);
    rig.fx.storage.clone().update_contact(&updated).unwrap();
    people.reverse();
    assert!(
        rig.engine
            .execute(Command::RemoveContactsChecked {
                people: people.clone(),
                expected: Vec::new(),
            })
            .is_err()
    );
    assert_eq!(contacts(&rig).len(), 2);
    rig.drain();
    rig.engine
        .execute(Command::RemoveContactsChecked { people, expected })
        .unwrap();
    assert!(contacts(&rig).is_empty());
    assert_eq!(
        rig.drain()
            .into_iter()
            .filter(|event| *event == Event::ContactsChanged)
            .count(),
        1
    );
}

#[test]
fn checked_edits_and_removals_refuse_changed_snapshots() {
    let rig = rig();
    let original = add(&rig, "Ada", "ada@example.org");
    let mut current = state_of(&rig, original.id).unwrap();

    for changed in [
        Contact {
            fields: fields("Ada Lovelace", "ada@example.org"),
            ..original.clone()
        },
        Contact {
            source: Some(ContactSource {
                account: rig.account,
                addressbook: "Contacts".to_owned(),
            }),
            ..original.clone()
        },
        Contact {
            uid: "replacement".to_owned(),
            ..original.clone()
        },
        Contact {
            collected: true,
            ..original.clone()
        },
    ] {
        current.contact = changed;
        rig.fx.storage.clone().update_contact(&current).unwrap();
        rig.drain();
        for command in [
            Command::EditContactChecked {
                original: Box::new(original.clone()),
                fields: Box::new(fields("Old draft", "old@example.org")),
            },
            Command::RemoveContactChecked {
                original: Box::new(original.clone()),
            },
        ] {
            let error = rig.engine.execute(command).unwrap_err();
            assert_eq!(Failure::from(error).kind, FailureKind::Conflict);
        }
        assert_eq!(state_of(&rig, original.id), Some(current.clone()));
        assert!(!rig.drain().contains(&Event::ContactsChanged));
    }
}

#[test]
fn checked_edits_and_removals_ignore_usage_and_refuse_missing_contacts() {
    let rig = rig();
    let original = add(&rig, "Ada", "ada@example.org");
    let mut current = state_of(&rig, original.id).unwrap();
    current.contact.uses = 2;
    current.contact.last_used = Some(NOW);
    rig.fx.storage.clone().update_contact(&current).unwrap();

    rig.engine
        .execute(Command::EditContactChecked {
            original: Box::new(original.clone()),
            fields: Box::new(fields("Ada Lovelace", "ada@example.org")),
        })
        .unwrap();
    let mut updated = named(&rig, "Ada Lovelace");
    assert_eq!(updated.uses, 2);
    assert_eq!(updated.last_used, Some(NOW));
    updated.uses = 0;
    updated.last_used = None;
    rig.engine
        .execute(Command::RemoveContactChecked {
            original: Box::new(updated.clone()),
        })
        .unwrap();
    assert!(contacts(&rig).is_empty());

    for command in [
        Command::RemoveContactChecked {
            original: Box::new(updated),
        },
        Command::EditContactChecked {
            original: Box::new(original),
            fields: Box::new(fields("Old draft", "old@example.org")),
        },
    ] {
        let error = rig.engine.execute(command).unwrap_err();
        assert_eq!(Failure::from(error).kind, FailureKind::Conflict);
    }
    assert!(contacts(&rig).is_empty());
}

#[test]
fn a_contact_needs_a_name_or_an_address_and_a_real_one() {
    let rig = rig();
    let add = |fields| {
        rig.engine.execute(Command::AddContact {
            fields,
            account: None,
            group: None,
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

fn review_import(rig: &Rig, text: &str) -> (fluxmail_proto::ContactImport, Bytes) {
    let review = rig
        .engine
        .vcard_import_review(Bytes(text.as_bytes().to_vec()))
        .unwrap();
    (review.changes, review.version)
}

fn checked_import(
    rig: &Rig,
    text: &str,
    expected: Bytes,
    replace_existing: bool,
) -> Result<(), Error> {
    rig.engine.execute(Command::ImportVcardChecked {
        data: Bytes(text.as_bytes().to_vec()),
        expected,
        replace_existing,
    })
}

#[test]
fn vcard_import_rejects_conflicting_ids_before_writing_any_card() {
    let rig = rig();
    let ada = card("a", "Ada", "ada@example.org");
    let bob = card("b", "Bob", "bob@example.org");
    let team = "BEGIN:VCARD\r\nVERSION:4.0\r\nUID:team\r\nKIND:group\r\nFN:Friends\r\nMEMBER:a\r\nEND:VCARD\r\n";
    import(&rig, &format!("{ada}{team}")).unwrap();
    let before = export(&rig, Vec::new()).unwrap();
    rig.drain();
    for conflict in [
        team.replace("UID:team", "UID:a"),
        ada.replace("UID:a", "UID:team"),
        ada.replace("UID:a", "UID:a\r\nUID:other"),
        bob.replace("FN:Bob", "FN:Bobby"),
        bob.replace("X-KEEP:yes", "X-KEEP:no"),
        team.replace("UID:team", "UID:b"),
    ] {
        let text = format!("{bob}{conflict}");
        let result = rig.engine.query(Query::VcardImportReview {
            data: Bytes(text.as_bytes().to_vec()),
        });
        assert!(matches!(result, Err(Error::ContactImportConflict)));
        let error = import(&rig, &text).unwrap_err();
        assert_eq!(Failure::from(error).kind, FailureKind::Conflict);
        assert_eq!(export(&rig, Vec::new()).unwrap(), before);
        assert!(
            !rig.drain()
                .iter()
                .any(|event| matches!(event, Event::ContactsChanged | Event::ContactsImported(_)))
        );
    }
}

#[test]
fn vcard_import_counts_equivalent_repetitions_once() {
    let rig = rig();
    let ada = card("a", "Ada", "ada@example.org");
    let reordered = "BEGIN:VCARD\r\nVERSION:3.0\r\nFN:Ada\r\nX-KEEP:yes\r\nEMAIL:ada@example.org\r\nUID:a\r\nREV:20240101T000000Z\r\nEND:VCARD\r\n";
    let file = format!("{ada}{ada}{reordered}");
    let (changes, version) = review_import(&rig, &file);
    assert_eq!((changes.added, changes.updated), (1, 0));
    assert!(contacts(&rig).is_empty());
    checked_import(&rig, &file, version, false).unwrap();
    assert_eq!(names(&contacts(&rig)), ["Ada"]);
    assert_eq!(
        review_import(&rig, &file).0,
        fluxmail_proto::ContactImport::default()
    );
}

#[test]
fn checked_vcard_import_can_keep_local_cards_and_groups_then_replace_them_explicitly() {
    let rig = rig();
    let ada = card("a", "Ada", "ada@example.org");
    let team = "BEGIN:VCARD\r\nVERSION:4.0\r\nUID:team\r\nKIND:group\r\nFN:Friends\r\nMEMBER:a\r\nEND:VCARD\r\n";
    import(&rig, &format!("{ada}{team}")).unwrap();
    let original = named(&rig, "Ada");
    let group = groups(&rig).remove(0);
    let file = format!(
        "{}{}{}",
        card("b", "Bob", "bob@example.org"),
        ada.replace("FN:Ada", "FN:New name"),
        team.replace("MEMBER:a", "MEMBER:b")
    );
    rig.drain();
    let (changes, version) = review_import(&rig, &file);
    assert_eq!((changes.added, changes.updated), (1, 2));
    assert!(!rig.drain().contains(&Event::ContactsChanged));
    checked_import(&rig, &file, version, false).unwrap();
    assert_eq!(named(&rig, "Ada"), original);
    assert_eq!(groups(&rig), [group]);
    assert!(
        rig.drain()
            .contains(&Event::ContactsImported(fluxmail_proto::ContactImport {
                added: 1,
                updated: 0,
            }))
    );
    let (changes, version) = review_import(&rig, &file);
    assert_eq!((changes.added, changes.updated), (0, 2));
    let mut updated = state_of(&rig, original.id).unwrap();
    updated.contact.uses += 1;
    rig.fx.storage.clone().update_contact(&updated).unwrap();
    checked_import(&rig, &file, version, true).unwrap();
    let replaced = named(&rig, "New name");
    assert_eq!(replaced.id, original.id);
    assert_eq!(replaced.uses, updated.contact.uses);
    assert_eq!(groups(&rig).remove(0).members, [named(&rig, "Bob").id]);
}

#[test]
fn checked_vcard_import_stops_if_the_file_or_a_matching_card_changed() {
    let rig = rig();
    let ada = card("a", "Ada", "ada@example.org");
    import(&rig, &ada).unwrap();
    let file = format!(
        "{}{}",
        card("b", "Bob", "bob@example.org"),
        ada.replace("FN:Ada", "FN:New name")
    );
    let (_, version) = review_import(&rig, &file);
    assert!(matches!(
        checked_import(
            &rig,
            &file.replace("FN:Bob", "FN:Other"),
            version.clone(),
            true
        ),
        Err(Error::ContactImportConflict)
    ));
    let mut updated = state_of(&rig, named(&rig, "Ada").id).unwrap();
    updated.contact.fields.notes = "Do not overwrite me".into();
    rig.fx.storage.clone().update_contact(&updated).unwrap();
    assert!(matches!(
        checked_import(&rig, &file, version, true),
        Err(Error::ContactImportConflict)
    ));
    assert_eq!(contacts(&rig), [updated.contact]);
}

#[test]
fn vcard_import_protects_collected_targets_also_named_later_in_the_file() {
    let rig = rig();
    let mut storage = rig.fx.storage.clone();
    let id = storage
        .insert_contact(&stored(1, "Collected", "a@example.org", true, 7, Some(NOW)))
        .unwrap();
    let file = format!(
        "{}{}",
        card("new", "Shared address", "a@example.org"),
        card("uid-1", "Saved", "b@example.org")
    );
    import(&rig, &file).unwrap();
    let saved = named(&rig, "Saved");
    assert_eq!(saved.id, id);
    assert_eq!(saved.uses, 7);
    assert!(!saved.collected);
    assert_eq!(named(&rig, "Shared address").uses, 0);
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
fn same_named_remote_books_keep_group_membership_local_to_each_collection() {
    use fluxmail_proto::{ContactPageRequest, ContactScope};
    const SECOND: &str = "/dav/ada/second/";
    let rig = rig();
    dav(&rig);
    rig.fx.addressbook.add_book(SECOND, "Contacts");
    for (book, person, group) in [(BOOK, "Ada", "Lab A"), (SECOND, "Bea", "Lab B")] {
        rig.fx.addressbook.put(
            book,
            &format!("{book}person.vcf"),
            &card("same", person, &format!("{person}@example.org")),
        );
        rig.fx.addressbook.put(
            book,
            &format!("{book}group.vcf"),
            &format!("BEGIN:VCARD\r\nVERSION:4.0\r\nUID:group\r\nKIND:group\r\nFN:{group}\r\nMEMBER:urn:uuid:same\r\nEND:VCARD\r\n"),
        );
    }
    rig.fx.addressbook.put(
        SECOND,
        &format!("{SECOND}carla.vcf"),
        &card("carla", "Carla", "carla@example.org"),
    );
    sync(&rig);
    let ada = named(&rig, "Ada");
    let bea = named(&rig, "Bea");
    let carla = named(&rig, "Carla");
    let group = |name| {
        groups(&rig)
            .into_iter()
            .find(|row| row.name == name)
            .unwrap()
    };
    let first = group("Lab A");
    let second = group("Lab B");
    assert_eq!(first.source, second.source);
    assert_ne!(first.book, second.book);
    assert!(!serde_json::to_string(&first).unwrap().contains("/dav/"));
    assert_eq!(first.members, [ada.id]);
    assert_eq!(second.members, [bea.id]);
    let request = ContactPageRequest {
        scope: ContactScope::Group(first.id),
        ..Default::default()
    };
    let rows = page(&rig, request);
    assert_eq!(rows.total, 1);
    let member = rows.items.first().unwrap();
    assert_eq!(member.id, ada.id);
    assert_eq!(member.book, first.book);
    for command in [
        Command::AddContactGroupMembers {
            id: first.id,
            members: vec![carla.id],
        },
        Command::RemoveContactGroupMembers {
            id: first.id,
            members: vec![bea.id],
        },
        Command::AddContactGroup {
            name: "Unsafe".into(),
            members: vec![carla.id],
            account: Some(rig.account),
        },
    ] {
        assert!(matches!(
            rig.engine.execute(command),
            Err(Error::InvalidContact(_))
        ));
    }
    assert_eq!(group("Lab A").members, [ada.id]);
    // An assigned server UID must only change the groups in this book.
    let mut current = state_of(&rig, bea.id).unwrap();
    let mut storage = rig.fx.storage.clone();
    adopt_uid(&mut storage, &mut current, "updated".to_owned(), NOW).unwrap();
    storage.update_contact(&current).unwrap();
    assert_eq!(group("Lab A").members, [ada.id]);
    assert_eq!(group("Lab B").members, [bea.id]);
    adopt_uid(&mut storage, &mut current, bea.uid, NOW).unwrap();
    storage.update_contact(&current).unwrap();
    rig.engine
        .execute(Command::AddContactGroupMembers {
            id: second.id,
            members: vec![carla.id],
        })
        .unwrap();
    rig.engine
        .execute(Command::RemoveContact { id: ada.id })
        .unwrap();
    sync(&rig);
    assert!(group("Lab A").members.is_empty());
    let members = group("Lab B").members;
    assert_eq!(members.len(), 2);
    assert!(members.contains(&bea.id) && members.contains(&carla.id));
}

#[test]
fn importing_the_same_uid_never_retargets_a_remote_group() {
    use fluxmail_proto::{ContactPageRequest, ContactScope};
    let rig = rig();
    dav(&rig);
    rig.fx
        .addressbook
        .put(BOOK, &href("a"), &card("ua", "Ada", "ada@example.org"));
    rig.fx.addressbook.put(BOOK,&href("group"),"BEGIN:VCARD\r\nVERSION:4.0\r\nUID:team\r\nKIND:group\r\nFN:Team\r\nMEMBER:urn:uuid:ua\r\nEND:VCARD\r\n");
    sync(&rig);
    let ada = named(&rig, "Ada");
    import(&rig, &card("ua", "Imported", "elsewhere@example.org")).unwrap();
    let local = named(&rig, "Imported");
    assert!(local.source.is_none());
    let group = groups(&rig).remove(0);
    assert_eq!(group.members, [ada.id]);
    let selected = page(
        &rig,
        ContactPageRequest {
            scope: ContactScope::Group(group.id),
            ..Default::default()
        },
    );
    assert_eq!(selected.total, 1);
    assert_eq!(selected.items.first().unwrap().id, ada.id);
    assert!(
        rig.engine
            .execute(Command::AddContactGroupMembers {
                id: group.id,
                members: vec![local.id]
            })
            .is_err()
    );
    rig.engine
        .execute(Command::RemoveContact { id: local.id })
        .unwrap();
    assert_eq!(groups(&rig).remove(0).members, [ada.id]);
    assert_eq!(named(&rig, "Ada").fields, ada.fields);
}

#[test]
fn creating_a_local_group_uses_only_the_reviewed_unchanged_saved_contacts() {
    let rig = rig();
    let ada = add(&rig, "Ada", "shared@example.org");
    let grace = add(&rig, "Grace", "shared@example.org");
    let people = page(&rig, Default::default()).items;
    let create = |name: &str, people| {
        rig.engine.execute(Command::CreateContactGroupChecked {
            name: name.to_owned(),
            people,
        })
    };
    let mut storage = rig.fx.storage.clone();
    let mut current = state_of(&rig, grace.id).unwrap();
    current.contact.fields.department = Some("Different team".into());
    storage.update_contact(&current).unwrap();
    assert!(
        matches!(create("Lab", people.clone()), Err(Error::ContactChanged(id)) if id == grace.id)
    );
    current.contact.fields.department = None;
    current.contact.uses = 9;
    storage.update_contact(&current).unwrap();
    let mut alias = stored(99, "Duplicate", "other@example.org", false, 0, None);
    alias.contact.uid = ada.uid.to_uppercase();
    let alias = storage.insert_contact(&alias).unwrap();
    assert!(
        matches!(create("Lab", people.clone()), Err(Error::ContactChanged(id)) if id == ada.id)
    );
    storage.delete_contact(alias).unwrap();
    let mut repeated = people.clone();
    repeated.extend(people.clone());
    assert!(create("Lab", repeated).is_err());
    assert!(create("Lab", Vec::new()).is_err());
    assert!(groups(&rig).is_empty());
    let unrelated = add(&rig, "Later", "later@example.org");
    create("Lab", people.clone()).unwrap();
    assert!(create(" lab ", people.clone()).is_err());
    let group = groups(&rig).remove(0);
    assert_eq!(group.members, [ada.id, grace.id]);
    assert!(group.source.is_none());
    assert!(!group.members.contains(&unrelated.id));
    current.contact.collected = true;
    storage.update_contact(&current).unwrap();
    assert!(create("Unsaved", people.clone()).is_err());
    storage.delete_contact(grace.id).unwrap();
    assert!(create("Removed", people).is_err());
    assert_eq!(groups(&rig).len(), 1);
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
fn importing_a_file_without_uids_again_adds_nothing_and_says_so() {
    let rig = rig();
    let file = "BEGIN:VCARD\r\nVERSION:3.0\r\nFN:Ada\r\nEMAIL:ada@example.org\r\nEND:VCARD\r\n\
        BEGIN:VCARD\r\nVERSION:3.0\r\nFN:Bob\r\nEMAIL:bob@example.org\r\nEND:VCARD\r\n";
    let reports = |rig: &Rig| {
        rig.drain()
            .into_iter()
            .filter_map(|event| match event {
                Event::ContactsImported(report) => Some((report.added, report.updated)),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    import(&rig, file).unwrap();
    assert_eq!(reports(&rig), [(2, 0)]);
    import(&rig, file).unwrap();
    assert_eq!(reports(&rig), [(0, 0)]);
    assert_eq!(names(&contacts(&rig)), ["Ada", "Bob"]);
}

#[test]
fn a_department_recognizes_the_legacy_uid_without_merging_another_unit() {
    let rig = rig();
    let file = "BEGIN:VCARD\r\nVERSION:4.0\r\nFN:Ada\r\nORG:Example;Research\r\nEND:VCARD\r\n";
    let mut old = normalize(VCard::parse_all(file).unwrap().remove(0).fields(), false).unwrap();
    old.department = None;
    let uid = content_uid(&old, None).unwrap();
    import(&rig, &file.replace("FN:", &format!("UID:{uid}\r\nFN:"))).unwrap();
    let ada = named(&rig, "Ada");
    let fields = ContactFields {
        title: "Lead".to_owned(),
        department: None,
        ..ada.fields
    };
    rig.engine
        .execute(Command::UpdateContact { id: ada.id, fields })
        .unwrap();
    import(&rig, file).unwrap();
    let edited = named(&rig, "Ada");
    assert_eq!(contacts(&rig).len(), 1);
    assert_eq!(edited.uid, uid);
    assert_eq!(edited.fields.title, "Lead");
    assert_eq!(edited.fields.department.as_deref(), Some("Research"));
    for _ in 0..2 {
        import(&rig, &file.replace("Research", "Sales")).unwrap();
    }
    assert_eq!(contacts(&rig).len(), 2);
    let fields = ContactFields {
        department: Some(String::new()),
        ..edited.fields
    };
    rig.engine
        .execute(Command::UpdateContact { id: ada.id, fields })
        .unwrap();
    let card = export(&rig, vec![ada.id]).unwrap();
    assert!(card.contains("ORG:Example;\r\n"));
    assert!(!card.contains("Research"));
}

#[test]
fn importing_a_file_without_uids_again_keeps_what_was_edited_since() {
    let rig = rig();
    let file = "BEGIN:VCARD\r\nVERSION:3.0\r\nFN:Ada\r\nEMAIL:ada@example.org\r\nEND:VCARD\r\n\
        BEGIN:VCARD\r\nVERSION:4.0\r\nKIND:group\r\nFN:Team\r\nEND:VCARD\r\n";
    import(&rig, file).unwrap();
    let ada = named(&rig, "Ada");
    for command in [
        Command::UpdateContact {
            id: ada.id,
            fields: ContactFields {
                title: "Countess".to_owned(),
                ..ada.fields.clone()
            },
        },
        Command::AddContactGroupMembers {
            id: groups(&rig).remove(0).id,
            members: vec![ada.id],
        },
    ] {
        rig.engine.execute(command).unwrap();
    }
    // As saved: an edit also fills in the parts of the name.
    let edited = named(&rig, "Ada");
    assert_eq!(edited.fields.title, "Countess");
    rig.drain();
    import(&rig, file).unwrap();
    assert!(rig.drain().contains(&Event::ContactsImported(
        fluxmail_proto::ContactImport::default()
    )));
    assert_eq!(contacts(&rig), [edited]);
    let groups = groups(&rig);
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0].members, [ada.id]);
}

#[test]
fn a_contact_made_in_a_group_of_the_second_book_is_uploaded_there() {
    const WORK: &str = "/dav/ada/work/";
    let rig = rig();
    dav(&rig);
    rig.fx.addressbook.add_book(WORK, "Work");
    rig.fx.addressbook.put(
        WORK,
        &format!("{WORK}team.vcf"),
        "BEGIN:VCARD\r\nVERSION:4.0\r\nUID:team\r\nKIND:group\r\nFN:Team\r\nEND:VCARD\r\n",
    );
    sync(&rig);
    let group = groups(&rig).remove(0);
    for (name, address, group) in [
        ("Ada", "ada@example.org", Some(group.id)),
        ("Bob", "bob@example.org", None),
    ] {
        rig.engine
            .execute(Command::AddContact {
                fields: fields(name, address),
                account: Some(rig.account),
                group,
            })
            .unwrap();
    }
    sync(&rig);
    // Ada beside the group, and Bob in the first book.
    assert_eq!(rig.fx.addressbook.count(WORK), 2);
    assert_eq!(rig.fx.addressbook.count(BOOK), 1);
    let ada = named(&rig, "Ada");
    assert_eq!(ada.source, group.source);
    assert_eq!(state_of(&rig, ada.id).unwrap().state, ContactState::Clean);
    assert_eq!(groups(&rig).remove(0).members, [ada.id]);
    assert_eq!(named(&rig, "Bob").source.unwrap().addressbook, "Contacts");
}

#[test]
fn a_contact_added_with_a_synced_group_joins_it_in_its_own_book() {
    let rig = rig();
    dav(&rig);
    rig.fx.addressbook.put(
        BOOK,
        &href("group"),
        "BEGIN:VCARD\r\nVERSION:4.0\r\nUID:team\r\nKIND:group\r\nFN:Team\r\nEND:VCARD\r\n",
    );
    sync(&rig);
    let group = groups(&rig).remove(0);
    let add = |account| {
        rig.engine.execute(Command::AddContact {
            fields: fields("Ada", "ada@example.org"),
            account,
            group: Some(group.id),
        })
    };
    assert!(matches!(add(None), Err(Error::InvalidContact(_))));
    assert!(contacts(&rig).is_empty());
    add(Some(rig.account)).unwrap();
    let ada = named(&rig, "Ada");
    assert_eq!(ada.source, group.source);
    assert_eq!(groups(&rig).remove(0).members, [ada.id]);
}

/// A server that looks up a group's members (JMAP) refuses a group listing a
/// card it does not have, so a group waits for its new members; for one that
/// is refused for good it waits no longer than until that is settled.
#[test]
fn a_group_is_not_uploaded_before_its_new_members() {
    let rig = rig();
    dav(&rig);
    let book = &rig.fx.addressbook;
    book.put(
        BOOK,
        &href("group"),
        "BEGIN:VCARD\r\nVERSION:4.0\r\nUID:team\r\nKIND:group\r\nFN:Team\r\nEND:VCARD\r\n",
    );
    sync(&rig);
    let group = groups(&rig).remove(0);
    rig.engine
        .execute(Command::AddContact {
            fields: fields("Ada", "ada@example.org"),
            account: Some(rig.account),
            group: Some(group.id),
        })
        .unwrap();
    let lists_a_member = || {
        book.card(BOOK, &href("group"))
            .unwrap()
            .1
            .contains("MEMBER")
    };

    book.refuse("FN:Ada", RemoteErrorKind::Denied);
    sync_conflict(&rig);
    assert!(!lists_a_member());

    sync(&rig);
    assert!(lists_a_member());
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

fn sync_conflict(rig: &Rig) {
    let error = rig
        .engine
        .execute(Command::SyncContacts {
            account: rig.account,
        })
        .unwrap_err();
    assert_eq!(Failure::from(error).kind, FailureKind::Conflict);
}

fn state_of(rig: &Rig, id: ContactId) -> Option<StoredContact> {
    use crate::Storage as _;
    rig.fx.storage.contact(id).unwrap()
}

/// An action that tells the test when it began, then waits until the test
/// lets it go on or is over.
fn gate() -> (
    impl FnOnce() + Send + 'static,
    mpsc::Receiver<()>,
    mpsc::Sender<()>,
) {
    let (begin, began) = mpsc::channel();
    let (release, released) = mpsc::channel();
    let action = move || {
        let _test_is_over = begin.send(()).is_err() || released.recv().is_err();
    };
    (action, began, release)
}

/// A [`Parked`] rig whose mail goes to a server that keeps it.
fn sending_rig(fx: crate::testing::Fixture) -> (Parked, crate::engine::rig::Sent) {
    fx.server
        .add_mailbox("Sent", Some(fluxmail_proto::MailboxRole::Sent));
    let (rig, sent) = Rig::sending(fx);
    (Parked::new(rig), sent)
}

/// Sends a message and waits until it has left.
fn send_mail(rig: &Rig) {
    rig.engine
        .execute(Command::SendMessage {
            draft: fluxmail_proto::Draft {
                compose: fluxmail_proto::ComposeId(1),
                account: rig.account,
                identity: None,
                expected_sender: None,
                expected_mailbox: None,
                to: vec![crate::testing::person(None, "grace@example.org")],
                cc: Vec::new(),
                bcc: Vec::new(),
                subject: "Hello".to_owned(),
                text: Some("Hello Grace".to_owned()),
                html: None,
                attachments: Vec::new(),
                reply_of: None,
                forward_of: None,
                request_receipt: false,
                protection: None,
                dsn: None,
                require_tls: false,
                priority: None,
                sensitivity: None,
                reply_to: None,
                headers: Vec::new(),
                invitation: None,
                deliver_by: None,
            },
            replaces: None,
        })
        .unwrap();
}

fn mail_left(event: &Event) -> bool {
    matches!(event, Event::MessageSent { .. })
}

#[test]
fn mail_leaves_while_the_accounts_address_book_server_does_not_answer() {
    let (rig, sent) = sending_rig(server());
    dav(&rig);
    let books = rig.fx.addressbook.clone();
    books.put(BOOK, &href("a"), &card("ua", "Ada", "ada@example.org"));
    let (hold, reading, finish) = gate();
    books.during_next_fetch(hold);

    rig.drain();
    rig.round.send(()).unwrap();
    reading.recv().unwrap();
    send_mail(&rig);
    rig.until(mail_left);
    assert_eq!(sent.all().len(), 1);

    // The sync was only waiting, and ends as usual.
    finish.send(()).unwrap();
    rig.until(|event| *event == Event::ContactsChanged);
    assert!(names(&contacts(&rig)).contains(&"Ada"));
}

#[test]
fn an_address_book_server_removed_during_its_sync_leaves_nothing_behind() {
    use crate::Storage as _;
    type Removal = fn(&Rig);
    let removals: [(&str, Removal); 2] = [
        ("the server", |rig| set_dav(rig, None, None).unwrap()),
        ("the account", |rig| {
            rig.engine
                .execute(Command::RemoveAccount { id: rig.account })
                .unwrap();
        }),
    ];
    for (what, remove) in removals {
        for by_worker in [true, false] {
            let rig = rig();
            dav(&rig);
            let books = rig.fx.addressbook.clone();
            books.put(BOOK, &href("a"), &card("ua", "Ada", "ada@example.org"));
            let (hold, reading, finish) = gate();
            books.during_next_fetch(hold);
            std::thread::scope(|scope| {
                let asked = if by_worker {
                    rig.round.send(()).unwrap();
                    None
                } else {
                    let (engine, account) = (&rig.engine, rig.account);
                    Some(scope.spawn(move || engine.execute(Command::SyncContacts { account })))
                };
                reading.recv().unwrap();
                // Does not wait for the sync.
                remove(&rig);
                finish.send(()).unwrap();
                if let Some(asked) = asked {
                    assert!(matches!(asked.join().unwrap(), Err(Error::SyncStopped)));
                }
            });
            // Free again once the sync is over.
            drop(Claim::wait(&rig.engine.shared, rig.account));

            assert!(contacts(&rig).is_empty(), "{what}, {by_worker}");
            let books = rig.fx.storage.address_books(rig.account).unwrap();
            assert!(books.is_empty(), "{what}, {by_worker}");
        }
    }
}

#[test]
fn a_sync_asked_for_during_an_address_book_sync_follows_it() {
    let rig = rig();
    dav(&rig);
    let books = rig.fx.addressbook.clone();
    books.put(BOOK, &href("a"), &card("ua", "Ada", "ada@example.org"));
    let (hold, reading, finish) = gate();
    books.during_next_fetch(hold);
    rig.round.send(()).unwrap();
    reading.recv().unwrap();

    // Too late for the sync under way, which has sent its uploads.
    rig.engine
        .execute(Command::AddContact {
            fields: fields("Ben", "ben@example.org"),
            account: Some(rig.account),
            group: None,
        })
        .unwrap();
    rig.sync();
    let uploaded = || books.log().iter().any(|asked| asked.ends_with(" create"));
    assert!(!uploaded());
    finish.send(()).unwrap();

    // Nothing else asks for a sync. A hang here is the lost request.
    while !uploaded() {
        rig.until(|event| *event == Event::ContactsChanged);
    }
}

#[test]
fn a_slow_address_book_server_holds_up_no_other_account() {
    let fx = server();
    let slow = fx.account("ben@example.com").id;
    let (rig, sent) = sending_rig(fx);
    let books = rig.fx.addressbook.clone();
    books.add_book(BOOK, "Contacts");
    books.put(BOOK, &href("a"), &card("ua", "Ada", "ada@example.org"));
    for account in [rig.account, slow] {
        rig.engine
            .execute(Command::SetCardDav {
                account,
                settings: Some(dav_settings()),
                password: Some("dav password".to_owned()),
            })
            .unwrap();
    }

    std::thread::scope(|scope| {
        let (hold, reading, finish) = gate();
        books.during_next_fetch(hold);
        let engine = &rig.engine;
        let syncing = scope.spawn(move || engine.execute(Command::SyncContacts { account: slow }));
        reading.recv().unwrap();

        rig.drain();
        rig.round.send(()).unwrap();
        // The other account's own address book, then its mail.
        rig.until(|event| *event == Event::ContactsChanged);
        send_mail(&rig);
        rig.until(mail_left);
        assert_eq!(sent.all().len(), 1);

        finish.send(()).unwrap();
        syncing.join().unwrap().unwrap();
    });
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
            group: None,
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
            group: None,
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
fn a_retry_of_an_identical_creation_does_not_overwrite_or_duplicate_it() {
    let rig = rig();
    dav(&rig);
    rig.engine
        .execute(Command::AddContact {
            fields: fields("Ada", "ada@example.org"),
            account: Some(rig.account),
            group: None,
        })
        .unwrap();
    let ada = named(&rig, "Ada");
    let remote_href = href(ada.uid.strip_prefix("urn:uuid:").unwrap());
    let text = export(&rig, vec![ada.id]).unwrap();
    rig.fx.addressbook.put(BOOK, &remote_href, &text);

    rig.fx.addressbook.clear_log();
    sync(&rig);
    assert_eq!(
        rig.fx.addressbook.log(),
        [
            format!("put {remote_href} create"),
            format!("fetch {remote_href}"),
            format!("changes {BOOK}"),
        ]
    );
    assert_eq!(names(&contacts(&rig)), ["Ada"]);
    assert_eq!(named(&rig, "Ada").id, ada.id);
    assert_eq!(rig.fx.addressbook.card(BOOK, &remote_href).unwrap().1, text);
}

#[test]
fn a_conflicting_edit_is_kept_as_a_local_recovery_card() {
    let rig = rig();
    dav(&rig);
    rig.fx
        .addressbook
        .put(BOOK, &href("a"), &card("ua", "Ada", "ada@example.org"));
    sync(&rig);
    let ada = named(&rig, "Ada");
    let mut draft = fields("Ada Local", "local@example.org");
    draft.notes = "Local revision".to_owned();
    rig.engine
        .execute(Command::EditContactChecked {
            original: Box::new(ada.clone()),
            fields: Box::new(draft),
        })
        .unwrap();
    rig.fx.addressbook.put(
        BOOK,
        &href("a"),
        &card("ua", "Ada Server", "ada@example.org"),
    );
    rig.fx.addressbook.clear_log();
    rig.drain();
    sync_conflict(&rig);
    assert!(rig.drain().contains(&Event::ContactsChanged));
    // The remote card was read again after its upload was refused.
    assert_eq!(
        rig.fx.addressbook.log(),
        [
            format!("put {} match \"1\"", href("a")),
            format!("fetch {}", href("a")),
            format!("changes {BOOK}")
        ]
    );
    let server = named(&rig, "Ada Server");
    assert_eq!(server.id, ada.id);
    assert_eq!(server.uid, ada.uid);
    let kept = state_of(&rig, ada.id).unwrap();
    assert_eq!(kept.state, ContactState::Clean);
    assert_eq!(kept.link.unwrap().etag.as_deref(), Some("\"2\""));
    let (_, text) = rig.fx.addressbook.card(BOOK, &href("a")).unwrap();
    assert!(text.contains("Ada Server"), "{text}");
    let recovered = named(&rig, "Sync conflict: Ada Local");
    assert_ne!(recovered.id, ada.id);
    assert_ne!(recovered.uid, ada.uid);
    assert_eq!(recovered.source, None);
    assert_eq!(
        recovered.fields.emails,
        fields("Ada", "local@example.org").emails
    );
    assert_eq!(recovered.fields.notes, "Local revision");
    let exported = export(&rig, vec![recovered.id]).unwrap();
    let parsed = VCard::parse_all(&exported).unwrap();
    assert_eq!(parsed.first().and_then(VCard::uid), Some(recovered.uid));
    assert!(exported.contains("X-KEEP:yes"), "{exported}");
    assert!(
        exported.contains("X-FLUXMAIL-ORIGINAL-FN:Ada Local"),
        "{exported}"
    );

    rig.fx.addressbook.clear_log();
    sync(&rig);
    assert_eq!(rig.fx.addressbook.log(), [format!("changes {BOOK}")]);
    assert_eq!(
        names(&contacts(&rig)),
        ["Ada Server", "Sync conflict: Ada Local"]
    );
    assert_eq!(rig.fx.addressbook.count(BOOK), 1);
}

/// A card the server fails to give is neither gone nor settled: it stays as
/// it is, an edit of it included, while the others sync, and it is asked for
/// again.
#[test]
fn a_card_the_server_cannot_give_is_kept_and_asked_for_again() {
    let rig = rig();
    dav(&rig);
    let book = &rig.fx.addressbook;
    book.put(BOOK, &href("a"), &card("ua", "Ada", "ada@example.org"));
    book.put(BOOK, &href("g"), &card("ug", "Grace", "grace@example.org"));
    sync(&rig);
    let ada = named(&rig, "Ada");
    rig.engine
        .execute(Command::EditContactChecked {
            original: Box::new(ada.clone()),
            fields: Box::new(fields("Ada Local", "ada@example.org")),
        })
        .unwrap();
    book.put(
        BOOK,
        &href("a"),
        &card("ua", "Ada Server", "ada@example.org"),
    );
    book.put(
        BOOK,
        &href("g"),
        &card("ug", "Grace Server", "grace@example.org"),
    );
    book.put(BOOK, &href("e"), &card("ue", "Edsger", "e@example.org"));
    book.set_unreadable(&href("a"), true);
    book.set_unreadable(&href("e"), true);

    sync(&rig);
    assert_eq!(names(&contacts(&rig)), ["Ada Local", "Grace Server"]);
    assert_eq!(
        state_of(&rig, ada.id).unwrap().state,
        ContactState::Modified
    );
    assert_eq!(book.count(BOOK), 3, "nothing was uploaded in its place");

    book.set_unreadable(&href("a"), false);
    book.set_unreadable(&href("e"), false);
    sync_conflict(&rig);
    assert_eq!(
        names(&contacts(&rig)),
        [
            "Ada Server",
            "Edsger",
            "Grace Server",
            "Sync conflict: Ada Local"
        ]
    );
}

/// Syncs, expecting the failure of a server that answered an upload with an
/// HTTP 500.
fn sync_failed(rig: &Rig) {
    let result = rig.engine.execute(Command::SyncContacts {
        account: rig.account,
    });
    assert!(
        matches!(&result, Err(Error::Remote(remote)) if remote.kind == RemoteErrorKind::Unreachable),
        "{result:?}"
    );
}

/// An HTTP 500 to one card's upload or removal is neither a refusal nor the
/// end of the sync: that change waits, the rest goes on, and the sync says
/// so.
#[test]
fn a_change_the_server_fails_at_waits_and_holds_up_nothing_else() {
    let rig = rig();
    dav(&rig);
    let book = &rig.fx.addressbook;
    for (name, person) in [("a", "Ada"), ("b", "Bea"), ("d", "Dee Broken")] {
        let mail = format!("{name}@example.org");
        book.put(BOOK, &href(name), &card(&format!("u{name}"), person, &mail));
    }
    sync(&rig);
    for (name, local, mail) in [
        ("Ada", "Ada Broken", "a@example.org"),
        ("Bea", "Bea Local", "b@example.org"),
    ] {
        rig.engine
            .execute(Command::UpdateContact {
                id: named(&rig, name).id,
                fields: fields(local, mail),
            })
            .unwrap();
    }
    let dee = named(&rig, "Dee Broken");
    rig.engine
        .execute(Command::RemoveContact { id: dee.id })
        .unwrap();
    rig.engine
        .execute(Command::AddContact {
            fields: fields("Grace Broken", "g@example.org"),
            account: Some(rig.account),
            group: None,
        })
        .unwrap();
    let grace = named(&rig, "Grace Broken");
    book.put(BOOK, &href("c"), &card("uc", "Cy", "c@example.org"));
    book.refuse("Broken", RemoteErrorKind::Unreachable);
    book.clear_log();

    sync_failed(&rig);
    let held = ["Ada Broken", "Bea Local", "Cy", "Grace Broken"];
    assert_eq!(names(&contacts(&rig)), held);
    let (_, bea) = book.card(BOOK, &href("b")).unwrap();
    assert!(bea.contains("FN:Bea Local"), "{bea}");
    for (id, state) in [
        (named(&rig, "Ada Broken").id, ContactState::Modified),
        (dee.id, ContactState::Deleted),
        (grace.id, ContactState::Created),
    ] {
        assert_eq!(state_of(&rig, id).unwrap().state, state);
    }

    // The server took the new card before it failed: it is not read as a
    // second contact while its upload waits.
    let taken = book
        .log()
        .into_iter()
        .find_map(|line| {
            let href = line.strip_prefix("put ")?.strip_suffix(" create")?;
            Some(href.to_owned())
        })
        .unwrap();
    book.put(
        BOOK,
        &taken,
        &card(&grace.uid, "Grace Broken", "g@example.org"),
    );
    sync_failed(&rig);
    assert_eq!(names(&contacts(&rig)), held);
}

/// A server that fails at every upload is not sent them all, and is still
/// read.
#[test]
fn a_server_that_fails_every_upload_is_not_sent_them_all() {
    let rig = rig();
    dav(&rig);
    sync(&rig);
    for index in 0..8 {
        rig.engine
            .execute(Command::AddContact {
                fields: fields(&format!("Broken {index}"), &format!("b{index}@example.org")),
                account: Some(rig.account),
                group: None,
            })
            .unwrap();
    }
    let book = &rig.fx.addressbook;
    book.put(BOOK, &href("c"), &card("uc", "Cy", "c@example.org"));
    book.refuse("Broken", RemoteErrorKind::Unreachable);
    book.clear_log();

    sync_failed(&rig);
    let puts = book
        .log()
        .iter()
        .filter(|line| line.starts_with("put "))
        .count();
    assert_eq!(puts, 5);
    assert_eq!(contacts(&rig).len(), 9, "the eight and Cy");
}

/// Cards that fail every time do not keep the others from being uploaded,
/// and each of them gets its turn.
#[test]
fn cards_that_always_fail_do_not_hold_back_the_others() {
    let rig = rig();
    dav(&rig);
    sync(&rig);
    let add = |name: &str, address: &str| {
        rig.engine
            .execute(Command::AddContact {
                fields: fields(name, address),
                account: Some(rig.account),
                group: None,
            })
            .unwrap();
    };
    for index in 0..7 {
        add(&format!("Broken {index}"), &format!("b{index}@example.org"));
    }
    add("Zoe", "zoe@example.org");
    let book = &rig.fx.addressbook;
    book.refuse("Broken", RemoteErrorKind::Unreachable);

    sync_failed(&rig);
    assert_eq!(book.count(BOOK), 0);
    sync_failed(&rig);
    assert_eq!(book.count(BOOK), 1);
    let puts = || -> HashSet<String> {
        book.log()
            .into_iter()
            .filter(|line| line.starts_with("put "))
            .collect()
    };
    book.clear_log();
    sync_failed(&rig);
    let third = puts();
    book.clear_log();
    sync_failed(&rig);
    assert_eq!(third.len(), 5);
    assert_eq!(third.union(&puts()).count(), 7, "every one had a turn");
}

/// Nor those of another book, once it has failed at one of them too.
#[test]
fn cards_that_always_fail_do_not_hold_back_another_book() {
    const WORK: &str = "/dav/ada/work/";
    let rig = rig();
    dav(&rig);
    let book = &rig.fx.addressbook;
    book.add_book(WORK, "Work");
    let zoe = format!("{WORK}z.vcf");
    book.put(WORK, &zoe, &card("uz", "Zoe", "zoe@example.org"));
    sync(&rig);
    for index in 0..5 {
        rig.engine
            .execute(Command::AddContact {
                fields: fields(&format!("Broken {index}"), &format!("b{index}@example.org")),
                account: Some(rig.account),
                group: None,
            })
            .unwrap();
    }
    rig.engine
        .execute(Command::UpdateContact {
            id: named(&rig, "Zoe").id,
            fields: fields("Zoe Local", "zoe@example.org"),
        })
        .unwrap();
    book.refuse("Broken", RemoteErrorKind::Unreachable);
    book.refuse("Zoe", RemoteErrorKind::Unreachable);
    sync_failed(&rig);
    sync_failed(&rig);

    book.accept_all();
    book.refuse("Broken", RemoteErrorKind::Unreachable);
    sync_failed(&rig);

    let (_, stored) = book.card(WORK, &zoe).unwrap();
    assert!(stored.contains("FN:Zoe Local"), "{stored}");
}

/// A sync that ends before the uploads does not forget which cards fail.
#[test]
fn an_interrupted_sync_keeps_the_turns_of_the_cards_that_fail() {
    let rig = rig();
    dav(&rig);
    sync(&rig);
    let names = (0..7).map(|index| format!("Broken {index}"));
    for name in names.chain(["Zoe".to_owned()]) {
        rig.engine
            .execute(Command::AddContact {
                fields: fields(&name, "someone@example.org"),
                account: Some(rig.account),
                group: None,
            })
            .unwrap();
    }
    let book = &rig.fx.addressbook;
    book.refuse("Broken", RemoteErrorKind::Unreachable);
    sync_failed(&rig);
    assert_eq!(book.count(BOOK), 0);

    book.set_listing_down(true);
    sync_failed(&rig);
    book.set_listing_down(false);
    sync_failed(&rig);

    assert_eq!(book.count(BOOK), 1, "Zoe");
}

/// The same on a server that names the cards itself: only the UID says that
/// the card is the contact that waits.
#[test]
fn a_new_card_the_server_took_and_then_failed_is_not_a_second_contact() {
    let rig = rig();
    dav(&rig);
    let book = &rig.fx.addressbook;
    book.assign_hrefs();
    sync(&rig);
    rig.engine
        .execute(Command::AddContact {
            fields: fields("Grace", "g@example.org"),
            account: Some(rig.account),
            group: None,
        })
        .unwrap();
    let grace = named(&rig, "Grace");
    let placed = format!("{BOOK}srv1");
    book.put(BOOK, &placed, &card(&grace.uid, "Grace", "g@example.org"));
    book.refuse("Grace", RemoteErrorKind::Unreachable);

    sync_failed(&rig);
    assert_eq!(names(&contacts(&rig)), ["Grace"]);

    // Once the server answers, the contact takes its card over.
    book.accept_all();
    rig.engine
        .execute(Command::SyncContacts {
            account: rig.account,
        })
        .ok();
    let adopted = state_of(&rig, grace.id).unwrap();
    assert_eq!(adopted.link.unwrap().href, placed);
    assert_eq!(book.count(BOOK), 1);
    sync(&rig);
    assert_eq!(
        contacts(&rig)
            .iter()
            .filter(|contact| contact.fields.name == "Grace")
            .count(),
        1
    );
}

/// A card that waits does not hide that another ended in a conflict.
#[test]
fn a_conflict_is_told_beside_an_upload_the_server_failed_at() {
    let rig = rig();
    dav(&rig);
    let book = &rig.fx.addressbook;
    book.put(BOOK, &href("a"), &card("ua", "Ada", "ada@example.org"));
    sync(&rig);
    rig.engine
        .execute(Command::UpdateContact {
            id: named(&rig, "Ada").id,
            fields: fields("Ada Local", "ada@example.org"),
        })
        .unwrap();
    book.put(
        BOOK,
        &href("a"),
        &card("ua", "Ada Server", "ada@example.org"),
    );
    rig.engine
        .execute(Command::AddContact {
            fields: fields("Grace Broken", "g@example.org"),
            account: Some(rig.account),
            group: None,
        })
        .unwrap();
    book.refuse("Broken", RemoteErrorKind::Unreachable);
    sync_conflict(&rig);
}

/// Every card failing is the server failing, not one card: the sync says
/// so, and what the server would not take keeps waiting.
#[test]
fn a_sync_that_is_given_none_of_several_cards_fails() {
    const OTHER: &str = "/dav/ada/other/";
    let rig = rig();
    dav(&rig);
    let book = &rig.fx.addressbook;
    book.add_book(OTHER, "Other");
    sync(&rig);
    rig.engine
        .execute(Command::AddContact {
            fields: fields("Grace", "grace@example.org"),
            account: Some(rig.account),
            group: None,
        })
        .unwrap();
    let grace = named(&rig, "Grace");
    book.put(BOOK, &href("a"), &card("ua", "Ada", "ada@example.org"));
    book.put(BOOK, &href("b"), &card("ub", "Bea", "bea@example.org"));
    book.put(
        OTHER,
        &format!("{OTHER}c.vcf"),
        &card("uc", "Cy", "cy@example.org"),
    );
    book.set_unreadable(&href("a"), true);
    book.set_unreadable(&href("b"), true);
    book.refuse("Grace", RemoteErrorKind::Protocol);

    let result = rig.engine.execute(Command::SyncContacts {
        account: rig.account,
    });
    assert!(
        matches!(&result, Err(Error::Remote(remote)) if remote.kind == RemoteErrorKind::Protocol),
        "{result:?}"
    );
    assert_eq!(names(&contacts(&rig)), ["Cy", "Grace"]);
    assert_eq!(
        state_of(&rig, grace.id).unwrap().state,
        ContactState::Created
    );

    // One card that is not given holds up nothing.
    book.set_unreadable(&href("b"), false);
    sync_conflict(&rig);
    sync(&rig);
    assert_eq!(
        names(&contacts(&rig)),
        ["Bea", "Cy", "Sync conflict: Grace"]
    );
}

/// Once the good cards are held, the ones that stay bad are all a sync asks
/// for. That is not the server failing.
#[test]
fn cards_that_stay_bad_do_not_fail_the_syncs_of_a_book_that_gives_others() {
    let rig = rig();
    dav(&rig);
    let book = &rig.fx.addressbook;
    for (name, bad) in [("a", true), ("b", true), ("g", false), ("h", false)] {
        let mail = format!("{name}@example.org");
        book.put(BOOK, &href(name), &card(&format!("u{name}"), name, &mail));
        book.set_unreadable(&href(name), bad);
    }
    for _ in 0..3 {
        sync(&rig);
        assert_eq!(names(&contacts(&rig)), ["g", "h"]);
    }
    // What the server refuses is settled as in any other sync.
    rig.engine
        .execute(Command::AddContact {
            fields: fields("Grace", "grace@example.org"),
            account: Some(rig.account),
            group: None,
        })
        .unwrap();
    book.refuse("Grace", RemoteErrorKind::Protocol);
    sync_conflict(&rig);
    assert_eq!(names(&contacts(&rig)), ["g", "h", "Sync conflict: Grace"]);

    // Not even a card it gave before: now it is the server.
    book.set_unreadable(&href("g"), true);
    book.set_unreadable(&href("h"), true);
    let result = rig.engine.execute(Command::SyncContacts {
        account: rig.account,
    });
    assert!(
        matches!(&result, Err(Error::Remote(remote)) if remote.kind == RemoteErrorKind::Protocol),
        "{result:?}"
    );
}

/// The card a member's upload conflicts with is on the server, given or not.
#[test]
fn a_group_does_not_wait_for_a_member_the_server_holds_and_does_not_give() {
    let rig = rig();
    dav(&rig);
    let book = &rig.fx.addressbook;
    book.put(
        BOOK,
        &href("group"),
        "BEGIN:VCARD\r\nVERSION:4.0\r\nUID:team\r\nKIND:group\r\nFN:Team\r\nEND:VCARD\r\n",
    );
    sync(&rig);
    let group = groups(&rig).remove(0);
    rig.engine
        .execute(Command::AddContact {
            fields: fields("Ada", "ada@example.org"),
            account: Some(rig.account),
            group: Some(group.id),
        })
        .unwrap();
    let held = href(named(&rig, "Ada").uid.trim_start_matches("urn:uuid:"));
    book.put(BOOK, &held, &card("other", "Ada", "ada@example.org"));
    book.set_unreadable(&held, true);

    sync(&rig);
    let (_, text) = book.card(BOOK, &href("group")).unwrap();
    assert!(text.contains("MEMBER"), "{text}");
}

#[test]
fn editing_one_field_keeps_what_the_address_book_does_not_show() {
    let rig = rig();
    dav(&rig);
    // The same number under a second label and an address that is none are
    // left out of the contact, not off the card.
    rig.fx.addressbook.put(
        BOOK,
        &href("a"),
        "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:ua\r\nFN:Ada\r\nEMAIL:ada@example.org\r\n\
         EMAIL;TYPE=X400:c=gb ada\r\nTEL;TYPE=CELL:555\r\nTEL;TYPE=MAIN:555\r\nEND:VCARD\r\n",
    );
    sync(&rig);
    let ada = named(&rig, "Ada");
    let mut draft = ada.fields.clone();
    draft.title = "Engineer".to_owned();
    rig.engine
        .execute(Command::EditContactChecked {
            original: Box::new(ada),
            fields: Box::new(draft),
        })
        .unwrap();
    sync(&rig);
    let (_, text) = rig.fx.addressbook.card(BOOK, &href("a")).unwrap();
    for kept in [
        "TITLE:Engineer",
        "EMAIL;TYPE=X400:c=gb ada",
        "TEL;TYPE=CELL:555",
        "TEL;TYPE=MAIN:555",
    ] {
        assert!(text.contains(kept), "{kept} in {text}");
    }

    // Emptying a field that was shown still empties it on the card.
    let ada = named(&rig, "Ada");
    let mut draft = ada.fields.clone();
    draft.title.clear();
    draft.phones.clear();
    rig.engine
        .execute(Command::EditContactChecked {
            original: Box::new(ada),
            fields: Box::new(draft),
        })
        .unwrap();
    sync(&rig);
    let (_, text) = rig.fx.addressbook.card(BOOK, &href("a")).unwrap();
    assert!(!text.contains("TITLE"), "{text}");
    assert!(!text.contains("TEL"), "{text}");
}

#[test]
fn editing_a_list_keeps_its_entries_the_address_book_does_not_show() {
    let rig = rig();
    dav(&rig);
    rig.fx.addressbook.put(
        BOOK,
        &href("a"),
        "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:ua\r\nFN:Ada\r\nEMAIL:ada@example.org\r\n\
         EMAIL;TYPE=X400:c=gb ada\r\nTEL;TYPE=CELL:555\r\nTEL;TYPE=MAIN:555\r\n\
         TEL;TYPE=HOME:777\r\nEND:VCARD\r\n",
    );
    sync(&rig);
    let edit = |change: &dyn Fn(&mut ContactFields)| {
        let ada = named(&rig, "Ada");
        let mut draft = ada.fields.clone();
        change(&mut draft);
        rig.engine
            .execute(Command::EditContactChecked {
                original: Box::new(ada),
                fields: Box::new(draft),
            })
            .unwrap();
        sync(&rig);
        rig.fx.addressbook.card(BOOK, &href("a")).unwrap().1
    };

    let text = edit(&|draft| {
        draft.emails.push(ContactEmail {
            address: "ada@work.example.org".to_owned(),
            label: None,
        });
        draft.phones.retain(|phone| phone.number != "777");
    });
    for kept in [
        "ada@work.example.org",
        "EMAIL;TYPE=X400:c=gb ada",
        "TEL;TYPE=CELL:555",
        "TEL;TYPE=MAIN:555",
    ] {
        assert!(text.contains(kept), "{kept} in {text}");
    }
    assert!(!text.contains("777"), "{text}");

    // The same number under its second label goes with the one shown.
    let text = edit(&|draft| {
        draft.phones = vec![ContactPhone {
            number: "888".to_owned(),
            label: None,
        }];
    });
    assert!(text.contains("888"), "{text}");
    assert!(!text.contains("555"), "{text}");
    assert!(text.contains("EMAIL;TYPE=X400:c=gb ada"), "{text}");
}

#[test]
fn an_edit_made_while_a_remote_card_is_downloading_also_gets_a_recovery_copy() {
    let rig = rig();
    dav(&rig);
    rig.fx
        .addressbook
        .put(BOOK, &href("a"), &card("ua", "Ada", "ada@example.org"));
    sync(&rig);
    let ada = named(&rig, "Ada");
    let mut storage = rig.fx.storage.clone();
    rig.fx.addressbook.during_next_fetch(move || {
        let mut contact = storage.contact(ada.id).unwrap().unwrap();
        contact.contact.fields = fields("Ada During Fetch", "local@example.org");
        contact.vcard = Some(
            edited(
                contact.vcard.as_deref().unwrap(),
                &contact.contact.uid,
                &contact.contact.fields,
                NOW,
            )
            .unwrap(),
        );
        contact.state = ContactState::Modified;
        storage.update_contact(&contact).unwrap();
    });
    rig.fx.addressbook.put(
        BOOK,
        &href("a"),
        &card("ua", "Ada Server", "ada@example.org"),
    );
    sync_conflict(&rig);
    assert_eq!(
        names(&contacts(&rig)),
        ["Ada Server", "Sync conflict: Ada During Fetch"]
    );
}

#[test]
fn a_conflicting_edit_survives_an_unreadable_remote_card_without_retrying_the_write() {
    let rig = rig();
    dav(&rig);
    rig.fx
        .addressbook
        .put(BOOK, &href("a"), &card("ua", "Ada", "ada@example.org"));
    sync(&rig);
    let ada = named(&rig, "Ada");
    rig.engine
        .execute(Command::EditContactChecked {
            original: Box::new(ada),
            fields: Box::new(fields("Ada Local", "ada@example.org")),
        })
        .unwrap();
    rig.fx.addressbook.put(BOOK, &href("a"), "not a vCard");
    sync_conflict(&rig);
    let local = named(&rig, "Sync conflict: Ada Local");
    assert_eq!(local.source, None);
    assert_eq!(
        rig.fx.addressbook.card(BOOK, &href("a")).unwrap().1,
        "not a vCard"
    );

    rig.fx.addressbook.clear_log();
    sync(&rig);
    assert_eq!(rig.fx.addressbook.log(), [format!("changes {BOOK}")]);
    assert_eq!(names(&contacts(&rig)), ["Sync conflict: Ada Local"]);
}

#[test]
fn a_refused_edit_holds_up_no_other_card_and_is_not_sent_again() {
    let rig = rig();
    dav(&rig);
    rig.fx
        .addressbook
        .put(BOOK, &href("a"), &card("ua", "Ada", "ada@example.org"));
    rig.fx
        .addressbook
        .put(BOOK, &href("b"), &card("ub", "Bea", "bea@example.org"));
    sync(&rig);
    for (name, local) in [("Ada", "Ada Local"), ("Bea", "Bea Local")] {
        let contact = named(&rig, name);
        let address = contact.fields.emails.first().unwrap().address.clone();
        rig.engine
            .execute(Command::UpdateContact {
                id: contact.id,
                fields: fields(local, &address),
            })
            .unwrap();
    }
    rig.fx
        .addressbook
        .put(BOOK, &href("c"), &card("uc", "Cy", "cy@example.org"));
    // A read-only card, as in a book somebody shares.
    rig.fx
        .addressbook
        .refuse("Ada Local", RemoteErrorKind::Denied);
    sync_conflict(&rig);

    assert_eq!(
        names(&contacts(&rig)),
        ["Ada", "Bea Local", "Cy", "Sync conflict: Ada Local"]
    );
    let (_, bea) = rig.fx.addressbook.card(BOOK, &href("b")).unwrap();
    assert!(bea.contains("FN:Bea Local"), "{bea}");
    assert_eq!(named(&rig, "Sync conflict: Ada Local").source, None);

    rig.fx.addressbook.clear_log();
    sync(&rig);
    assert_eq!(rig.fx.addressbook.log(), [format!("changes {BOOK}")]);
}

#[test]
fn a_new_contact_the_server_refuses_stays_on_this_device_with_its_groups() {
    let rig = rig();
    dav(&rig);
    sync(&rig);
    rig.engine
        .execute(Command::AddContact {
            fields: fields("Grace", "grace@example.org"),
            account: Some(rig.account),
            group: None,
        })
        .unwrap();
    let grace = named(&rig, "Grace");
    rig.engine
        .execute(Command::AddContactGroup {
            name: "Friends".to_owned(),
            members: vec![grace.id],
            account: None,
        })
        .unwrap();
    rig.fx
        .addressbook
        .put(BOOK, &href("c"), &card("uc", "Cy", "cy@example.org"));
    rig.fx
        .addressbook
        .refuse("Grace", RemoteErrorKind::Protocol);
    sync_conflict(&rig);

    assert_eq!(names(&contacts(&rig)), ["Cy", "Sync conflict: Grace"]);
    let kept = named(&rig, "Sync conflict: Grace");
    assert_eq!((kept.id, kept.source), (grace.id, None));
    assert_eq!(groups(&rig).remove(0).members, [grace.id]);

    rig.fx.addressbook.clear_log();
    sync(&rig);
    assert_eq!(rig.fx.addressbook.log(), [format!("changes {BOOK}")]);
}

#[test]
fn a_refused_removal_brings_the_contact_back() {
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
    rig.fx.addressbook.refuse("Ada", RemoteErrorKind::Denied);
    sync_conflict(&rig);
    assert_eq!(named(&rig, "Ada").id, ada.id);

    rig.fx.addressbook.clear_log();
    sync(&rig);
    assert_eq!(rig.fx.addressbook.log(), [format!("changes {BOOK}")]);
}

#[test]
fn a_throttled_upload_ends_the_round_and_keeps_the_edit_waiting() {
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
    rig.fx
        .addressbook
        .refuse("Ada Local", RemoteErrorKind::RateLimited);
    rig.fx.addressbook.clear_log();
    let result = rig.engine.execute(Command::SyncContacts {
        account: rig.account,
    });
    assert!(
        matches!(&result, Err(Error::Remote(remote)) if remote.kind == RemoteErrorKind::RateLimited),
        "{result:?}"
    );
    assert_eq!(
        rig.fx.addressbook.log(),
        [format!("put {} match \"1\"", href("a"))]
    );
    assert_eq!(names(&contacts(&rig)), ["Ada Local"]);
    assert_eq!(
        state_of(&rig, ada.id).unwrap().state,
        ContactState::Modified
    );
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
fn a_conflicting_removal_restores_the_contact_and_keeps_its_group_memberships() {
    let rig = rig();
    dav(&rig);
    rig.fx
        .addressbook
        .put(BOOK, &href("a"), &card("ua", "Ada", "ada@example.org"));
    let group_card = "BEGIN:VCARD\r\nVERSION:4.0\r\nUID:team\r\nKIND:group\r\nFN:Team\r\nMEMBER:urn:uuid:ua\r\nEND:VCARD\r\n";
    rig.fx.addressbook.put(BOOK, &href("group"), group_card);
    sync(&rig);
    let ada = named(&rig, "Ada");
    assert_eq!(groups(&rig).first().unwrap().members, [ada.id]);
    rig.engine
        .execute(Command::RemoveContactChecked {
            original: Box::new(ada.clone()),
        })
        .unwrap();
    assert!(groups(&rig).first().unwrap().members.is_empty());
    rig.fx.addressbook.put(
        BOOK,
        &href("a"),
        &card("ua", "Ada Server", "ada@example.org"),
    );
    sync_conflict(&rig);
    assert_eq!(names(&contacts(&rig)), ["Ada Server"]);
    assert_eq!(groups(&rig).first().unwrap().members, [ada.id]);
    assert_eq!(rig.fx.addressbook.count(BOOK), 2);

    rig.fx.addressbook.clear_log();
    sync(&rig);
    assert_eq!(rig.fx.addressbook.log(), [format!("changes {BOOK}")]);
    let (_, remote_group) = rig.fx.addressbook.card(BOOK, &href("group")).unwrap();
    assert_eq!(remote_group, group_card);
}

#[test]
fn a_removal_without_a_known_version_never_deletes_a_server_card() {
    let rig = rig();
    dav(&rig);
    rig.fx
        .addressbook
        .put(BOOK, &href("a"), &card("ua", "Ada", "ada@example.org"));
    sync(&rig);
    let ada = named(&rig, "Ada");
    let mut stored = state_of(&rig, ada.id).unwrap();
    stored.link.as_mut().unwrap().etag = None;
    rig.fx.storage.clone().update_contact(&stored).unwrap();
    rig.engine
        .execute(Command::RemoveContactChecked {
            original: Box::new(ada),
        })
        .unwrap();
    rig.fx.addressbook.put(
        BOOK,
        &href("a"),
        &card("ua", "Ada Server", "ada@example.org"),
    );
    rig.fx.addressbook.clear_log();
    sync_conflict(&rig);
    assert_eq!(names(&contacts(&rig)), ["Ada Server"]);
    assert_eq!(
        rig.fx.addressbook.log(),
        [format!("fetch {}", href("a")), format!("changes {BOOK}")]
    );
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
    rig.round.send(()).unwrap();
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
fn a_password_saved_for_one_server_is_never_sent_to_another() {
    let rig = rig();
    dav(&rig);
    sync(&rig);
    let slot = SecretSlot::CardDavPassword(rig.account);
    let at = |url: &str| CardDavSettings {
        url: url.to_owned(),
        username: None,
    };

    // Another path on the same server keeps it.
    set_dav(&rig, Some(at("http://127.0.0.1:80/other/")), None).unwrap();
    sync(&rig);
    assert_eq!(
        rig.fx.secrets.get(slot).unwrap().as_deref(),
        Some("dav password")
    );

    // Another host and another port sign in with the mail password.
    for url in ["http://localhost/dav/", "http://localhost:8080/dav/"] {
        rig.fx.secrets.set(slot, "dav password").unwrap();
        rig.fx
            .addressbook
            .require_login("ada@example.com", PASSWORD);
        set_dav(&rig, Some(at(url)), None).unwrap();
        assert_eq!(rig.fx.secrets.get(slot).unwrap(), None, "{url}");
        sync(&rig);
    }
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
            group: None,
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
fn a_contact_saved_in_part_is_not_made_twice_and_the_rest_goes_up_later() {
    let rig = rig();
    jmap_contacts(&rig);
    sync(&rig);
    rig.engine
        .execute(Command::AddContact {
            fields: fields("Grace", "grace@example.org"),
            account: Some(rig.account),
            group: None,
        })
        .unwrap();
    let grace = named(&rig, "Grace");
    rig.fx
        .mail_book
        .cut_next_put_short(RemoteErrorKind::Unreachable);
    let result = rig.engine.execute(Command::SyncContacts {
        account: rig.account,
    });
    assert!(
        matches!(&result, Err(Error::Remote(remote)) if remote.kind == RemoteErrorKind::Unreachable),
        "{result:?}"
    );
    let kept = state_of(&rig, grace.id).unwrap();
    assert_eq!(kept.state, ContactState::Modified);
    let link = kept.link.unwrap();
    assert!(link.href.starts_with("b1/srv"), "{}", link.href);

    rig.fx.mail_book.clear_log();
    sync(&rig);
    assert_eq!(
        rig.fx.mail_book.log(),
        [
            format!("put {} match {}", link.href, link.etag.unwrap()),
            format!("changes {MAIL_BOOK}"),
        ]
    );
    assert_eq!(rig.fx.mail_book.count(MAIL_BOOK), 1);
    assert_eq!(state_of(&rig, grace.id).unwrap().state, ContactState::Clean);
}

#[test]
fn a_part_the_server_refuses_for_good_is_tried_once_more_and_then_kept_as_a_copy() {
    let rig = rig();
    jmap_contacts(&rig);
    sync(&rig);
    rig.engine
        .execute(Command::AddContact {
            fields: fields("Grace", "grace@example.org"),
            account: Some(rig.account),
            group: None,
        })
        .unwrap();
    let grace = named(&rig, "Grace");
    rig.fx
        .mail_book
        .cut_next_put_short(RemoteErrorKind::Protocol);
    sync(&rig);
    let link = state_of(&rig, grace.id).unwrap().link.unwrap();
    // What the server holds lacks the part it refused.
    rig.engine
        .execute(Command::UpdateContact {
            id: grace.id,
            fields: ContactFields {
                title: "Refused".to_owned(),
                ..fields("Grace", "grace@example.org")
            },
        })
        .unwrap();
    rig.fx
        .mail_book
        .refuse("Refused", RemoteErrorKind::Protocol);
    sync_conflict(&rig);
    assert_eq!(names(&contacts(&rig)), ["Grace", "Sync conflict: Grace"]);

    rig.fx.mail_book.clear_log();
    sync(&rig);
    assert_eq!(rig.fx.mail_book.log(), [format!("changes {MAIL_BOOK}")]);
    assert_eq!(rig.fx.mail_book.count(MAIL_BOOK), 1);
    assert_eq!(
        state_of(&rig, grace.id).unwrap().link.unwrap().href,
        link.href
    );
}

#[test]
fn a_retried_creation_reads_the_card_back_from_where_the_server_put_it() {
    let rig = rig();
    jmap_contacts(&rig);
    sync(&rig);
    rig.engine
        .execute(Command::AddContact {
            fields: fields("Grace", "grace@example.org"),
            account: Some(rig.account),
            group: None,
        })
        .unwrap();
    let grace = named(&rig, "Grace");
    // The answer to the first upload was lost, and another device has
    // changed the card since.
    let theirs = card(&grace.uid, "Grace Elsewhere", "grace@example.org");
    rig.fx.mail_book.put(MAIL_BOOK, "b1/x", &theirs);
    sync_conflict(&rig);
    assert_eq!(
        names(&contacts(&rig)),
        ["Grace Elsewhere", "Sync conflict: Grace"]
    );
    assert_eq!(named(&rig, "Grace Elsewhere").id, grace.id);
    assert_eq!(rig.fx.mail_book.count(MAIL_BOOK), 1);
    assert_eq!(rig.fx.mail_book.card(MAIL_BOOK, "b1/x").unwrap().1, theirs);
}

/// The members of the only group card the mail book's `href` holds.
fn uploaded_members(rig: &Rig, id: ContactId) -> Vec<String> {
    let link = state_of(rig, id).unwrap().link.unwrap();
    let (_, text) = rig.fx.mail_book.card(MAIL_BOOK, &link.href).unwrap();
    VCard::parse_all(&text).unwrap().remove(0).members()
}

#[test]
fn a_contact_the_server_names_is_listed_by_that_name_in_every_group() {
    let rig = rig();
    jmap_contacts(&rig);
    rig.fx.mail_book.names_uids();
    sync(&rig);
    rig.engine
        .execute(Command::AddContact {
            fields: fields("Grace", "grace@example.org"),
            account: Some(rig.account),
            group: None,
        })
        .unwrap();
    let opened = named(&rig, "Grace");
    // One group of this device, one that goes up in the same round.
    for (name, account) in [("Here", None), ("There", Some(rig.account))] {
        rig.engine
            .execute(Command::AddContactGroup {
                name: name.to_owned(),
                members: vec![opened.id],
                account,
            })
            .unwrap();
    }
    sync(&rig);

    let grace = named(&rig, "Grace");
    let link = state_of(&rig, grace.id).unwrap().link.unwrap();
    assert_eq!((grace.id, &grace.uid), (opened.id, &link.href));
    let found = groups(&rig);
    assert_eq!(found.len(), 2);
    for group in &found {
        assert_eq!(group.members, [grace.id], "{}", group.name);
    }
    let there = found.iter().find(|group| group.name == "There").unwrap();
    assert_eq!(uploaded_members(&rig, there.id), [link.href.as_str()]);

    // An editor opened before the upload can still save.
    rig.engine
        .execute(Command::EditContactChecked {
            original: Box::new(opened),
            fields: Box::new(fields("Grace Hopper", "grace@example.org")),
        })
        .unwrap();
    sync(&rig);
    let (_, text) = rig.fx.mail_book.card(MAIL_BOOK, &link.href).unwrap();
    assert!(text.contains("FN:Grace Hopper"), "{text}");
}

#[test]
fn a_contact_uploaded_under_a_uid_made_here_is_brought_to_the_servers_name() {
    let rig = rig();
    jmap_contacts(&rig);
    rig.fx.mail_book.names_uids();
    sync(&rig);
    rig.engine
        .execute(Command::AddContact {
            fields: fields("Grace", "grace@example.org"),
            account: Some(rig.account),
            group: None,
        })
        .unwrap();
    let grace = named(&rig, "Grace");
    rig.engine
        .execute(Command::AddContactGroup {
            name: "There".to_owned(),
            members: vec![grace.id],
            account: Some(rig.account),
        })
        .unwrap();
    let group = groups(&rig).remove(0).id;
    let old = state_of(&rig, group).unwrap().members;
    sync(&rig);
    // As an earlier version left it: both uploaded, both by the old UID.
    let mut storage = rig.fx.storage.clone();
    let mut contact = state_of(&rig, grace.id).unwrap();
    contact.contact.uid.clone_from(&grace.uid);
    storage.update_contact(&contact).unwrap();
    let mut listed = state_of(&rig, group).unwrap();
    listed.members = old;
    storage.update_contact(&listed).unwrap();

    sync(&rig);
    let href = contact.link.unwrap().href;
    assert_eq!(named(&rig, "Grace").uid, href);
    assert_eq!(groups(&rig).remove(0).members, [grace.id]);
    assert_eq!(uploaded_members(&rig, group), [href]);
    assert_eq!(state_of(&rig, group).unwrap().state, ContactState::Clean);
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
        group: None,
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
fn graph_contacts(mailbox: Option<&str>) -> Parked {
    use crate::Storage as _;
    let fx = server();
    let book = fx.mail_book.clone();
    let rig = Parked::new(Rig::equipped(fx, |services| {
        services.graph = Box::new(MailBook(book));
        services.authorizer = Box::new(NativeGrant(
            OAuthProvider::Microsoft,
            TokenPurpose::GraphContacts,
        ));
    }));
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
            group: None,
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
    rig.round.send(()).unwrap();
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
    let visible = contacts(&rig);
    let saved: Vec<&str> = visible
        .iter()
        .filter(|contact| !contact.collected)
        .map(|contact| contact.fields.name.as_str())
        .collect();
    assert_eq!(saved, ["Ada"]);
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

fn addresses_of(found: &[Contact]) -> Vec<String> {
    let mut addresses: Vec<String> = found
        .iter()
        .flat_map(|contact| {
            contact
                .fields
                .emails
                .iter()
                .map(|email| email.address.to_lowercase())
        })
        .collect();
    addresses.sort_unstable();
    addresses
}

#[test]
fn mail_history_fills_collected_contacts_once() {
    let fx = server();
    fx.server.deliver_raw(
        "INBOX",
        b"From: Bob <bob@example.org>\r\nTo: Ada <ada@example.com>, Carol <carol@example.org>\r\nCc: Dave <dave@example.org>\r\nSubject: Plans\r\n\r\nhi",
        unseen(),
    );
    let rig = Rig::new(fx);
    let found = contacts(&rig);
    assert_eq!(
        addresses_of(&found),
        ["bob@example.org", "carol@example.org", "dave@example.org"]
    );
    assert!(
        found
            .iter()
            .all(|contact| contact.collected && contact.uses == 1)
    );
    assert_eq!(
        found
            .iter()
            .find(|contact| contact.fields.emails[0].address == "bob@example.org")
            .map(|contact| contact.fields.name.as_str()),
        Some("Bob")
    );

    // A later round and a restart neither rescan nor add uses.
    rig.sync();
    let again = contacts(&rig);
    assert_eq!(addresses_of(&again), addresses_of(&found));
    assert!(
        again
            .iter()
            .all(|contact| contact.collected && contact.uses == 1)
    );
    let rig = rig.restart();
    assert!(
        contacts(&rig)
            .iter()
            .all(|contact| contact.collected && contact.uses == 1)
    );
}

#[test]
fn a_new_message_collects_its_sender_recipients_and_copies() {
    let rig = Rig::new(server());
    rig.fx.server.deliver_raw(
        "INBOX",
        b"From: Eve <eve@example.org>\r\nTo: Ada <ada@example.com>, eve@example.org\r\nCc: Carol <carol@example.org>, eve@example.org\r\nSubject: One\r\n\r\nhi",
        unseen(),
    );
    rig.sync();
    let found = contacts(&rig);
    assert_eq!(
        addresses_of(&found),
        ["carol@example.org", "eve@example.org"]
    );
    let eve = found
        .iter()
        .find(|contact| contact.fields.emails[0].address == "eve@example.org")
        .unwrap();
    assert!(eve.collected);
    assert_eq!(eve.uses, 1);

    // A later message counts again, once.
    rig.fx.server.deliver_raw(
        "INBOX",
        b"From: Eve <eve@example.org>\r\nTo: ada@example.com\r\nSubject: Two\r\n\r\nhi",
        unseen(),
    );
    rig.sync();
    let found = contacts(&rig);
    let uses = |address: &str| {
        found
            .iter()
            .find(|contact| contact.fields.emails[0].address == address)
            .map(|contact| contact.uses)
    };
    assert_eq!(uses("eve@example.org"), Some(2));
    assert_eq!(uses("carol@example.org"), Some(1));
    assert_eq!(uses("ada@example.com"), None);
}

#[test]
fn turning_off_remembering_contacts_stops_collection_and_keeps_records() {
    let rig = Rig::new(server());
    rig.fx.server.deliver_raw(
        "INBOX",
        b"From: Bob <bob@example.org>\r\nTo: ada@example.com\r\nSubject: One\r\n\r\nhi",
        unseen(),
    );
    rig.sync();
    assert_eq!(addresses_of(&contacts(&rig)), ["bob@example.org"]);

    rig.engine
        .execute(Command::SetRememberRecipients { enabled: false })
        .unwrap();
    rig.fx.server.deliver_raw(
        "INBOX",
        b"From: Carol <carol@example.org>\r\nTo: ada@example.com\r\nSubject: Two\r\n\r\nhi",
        unseen(),
    );
    rig.sync();
    let found = contacts(&rig);
    assert_eq!(addresses_of(&found), ["bob@example.org"]);
    assert_eq!(found[0].uses, 1);
    let cursor = rig.fx.storage.contact_scan_cursor(rig.account).unwrap();

    rig.fx.server.deliver_raw(
        "INBOX",
        b"From: Carol <carol@example.org>\r\nTo: ada@example.com\r\nSubject: Three\r\n\r\nhi",
        unseen(),
    );
    rig.sync();
    assert_eq!(
        rig.fx.storage.contact_scan_cursor(rig.account).unwrap(),
        cursor,
        "a disabled scan leaves its cursor in place"
    );

    rig.engine
        .execute(Command::SetRememberRecipients { enabled: true })
        .unwrap();
    rig.sync();
    assert_eq!(
        addresses_of(&contacts(&rig)),
        ["bob@example.org", "carol@example.org"]
    );
}

#[test]
fn a_disabled_history_setting_leaves_old_mail_uncollected() {
    let mut fx = server();
    fx.server.deliver_raw(
        "INBOX",
        b"From: Bob <bob@example.org>\r\nTo: ada@example.com\r\nSubject: Old\r\n\r\nhi",
        unseen(),
    );
    fx.storage.set_remember_recipients(false).unwrap();
    let mut rig = Rig::new(fx);
    assert!(contacts(&rig).is_empty());
    assert_eq!(
        rig.fx.storage.contact_scan_cursor(rig.account).unwrap(),
        MessageId::new(0)
    );

    rig.fx.storage.set_remember_recipients(true).unwrap();
    rig.sync();
    assert_eq!(addresses_of(&contacts(&rig)), ["bob@example.org"]);
}

#[test]
fn excluded_folders_do_not_contribute_contacts() {
    let fx = server();
    for (name, role, address) in [
        ("Junk", MailboxRole::Junk, "junk@example.org"),
        ("Trash", MailboxRole::Trash, "trash@example.org"),
        ("Drafts", MailboxRole::Drafts, "drafts@example.org"),
        ("Scheduled", MailboxRole::Scheduled, "scheduled@example.org"),
        ("Memos", MailboxRole::Memos, "memos@example.org"),
    ] {
        fx.server.add_mailbox(name, Some(role));
        fx.server.deliver_raw(
            name,
            format!("From: {address}\r\nTo: ada@example.com\r\nSubject: Ignored\r\n\r\nhi")
                .as_bytes(),
            unseen(),
        );
    }
    fx.server.deliver_raw(
        "Archive",
        b"From: Keep <keep@example.org>\r\nTo: ada@example.com\r\nSubject: Kept\r\n\r\nhi",
        unseen(),
    );
    let rig = Rig::new(fx);
    assert_eq!(addresses_of(&contacts(&rig)), ["keep@example.org"]);

    rig.fx.server.deliver_raw(
        "Junk",
        b"From: Later <later@example.org>\r\nTo: ada@example.com\r\nSubject: Junk\r\n\r\nhi",
        unseen(),
    );
    rig.sync();
    assert_eq!(addresses_of(&contacts(&rig)), ["keep@example.org"]);
}

#[test]
fn history_does_not_rewrite_an_existing_holder() {
    let mut fx = server();
    fx.server.deliver_raw(
        "INBOX",
        b"From: Bob <bob@example.org>\r\nTo: ada@example.com\r\nSubject: One\r\n\r\nhi",
        unseen(),
    );
    fx.server.deliver_raw(
        "INBOX",
        b"From: Robert <robert@example.org>\r\nTo: ada@example.com\r\nSubject: Two\r\n\r\nhi",
        unseen(),
    );
    fx.storage
        .insert_contact(&stored(0, "Bob", "bob@example.org", true, 7, Some(123)))
        .unwrap();
    fx.storage
        .insert_contact(&stored(
            0,
            "Robert",
            "robert@example.org",
            false,
            4,
            Some(456),
        ))
        .unwrap();
    let rig = Rig::new(fx);
    let found = contacts(&rig);
    assert_eq!(
        addresses_of(&found),
        ["bob@example.org", "robert@example.org"]
    );
    let bob = found
        .iter()
        .find(|contact| contact.fields.emails[0].address == "bob@example.org")
        .unwrap();
    assert!(bob.collected);
    assert_eq!(bob.uses, 7);
    assert_eq!(bob.last_used, Some(123));
    let robert = found
        .iter()
        .find(|contact| contact.fields.emails[0].address == "robert@example.org")
        .unwrap();
    assert!(!robert.collected);
    assert_eq!(robert.fields.name, "Robert");
    assert_eq!(robert.uses, 4);
    assert_eq!(robert.last_used, Some(456));
}

#[test]
fn a_removed_collected_contact_stays_removed_until_restored_or_saved() {
    let fx = server();
    fx.server.deliver_raw(
        "INBOX",
        b"From: Bob <Bob@example.org>\r\nTo: ada@example.com\r\nCc: carol@example.org\r\nSubject: One\r\n\r\nhi",
        unseen(),
    );
    let mut rig = Rig::new(fx);
    let bob = contacts(&rig)
        .into_iter()
        .find(|contact| contact.fields.emails[0].address == "Bob@example.org")
        .unwrap();
    rig.engine
        .execute(Command::RemoveContact { id: bob.id })
        .unwrap();
    assert_eq!(
        rig.fx.storage.forgotten_addresses().unwrap(),
        ["bob@example.org"]
    );

    // Neither new mail, a history rescan, sending nor a restart brings it back.
    rig.fx.server.deliver_raw(
        "INBOX",
        b"From: bob@example.org\r\nTo: ada@example.com\r\nSubject: Two\r\n\r\nhi",
        unseen(),
    );
    rig.sync();
    rig.fx
        .storage
        .set_contact_scan_cursor(rig.account, MessageId::new(0))
        .unwrap();
    rig.sync();
    let mut rig = rig.restart();
    assert_eq!(addresses_of(&contacts(&rig)), ["carol@example.org"]);

    // Restoring collects it at once from the mail already here.
    rig.engine
        .execute(Command::RestoreForgottenAddresses {
            addresses: vec!["BOB@example.org".to_owned()],
        })
        .unwrap();
    assert!(rig.fx.storage.forgotten_addresses().unwrap().is_empty());
    assert_eq!(
        addresses_of(&contacts(&rig)),
        ["bob@example.org", "carol@example.org"]
    );

    // Saving a contact for a removed address lets mail collect it again.
    let carol = contacts(&rig)
        .into_iter()
        .find(|contact| contact.fields.emails[0].address == "carol@example.org")
        .unwrap();
    rig.engine
        .execute(Command::RemoveContact { id: carol.id })
        .unwrap();
    let saved = add(&rig, "Carol", "Carol@example.org");
    assert!(rig.fx.storage.forgotten_addresses().unwrap().is_empty());
    rig.engine
        .execute(Command::RemoveContact { id: saved.id })
        .unwrap();
    rig.fx
        .storage
        .set_contact_scan_cursor(rig.account, MessageId::new(0))
        .unwrap();
    rig.sync();
    assert_eq!(
        addresses_of(&contacts(&rig)),
        ["bob@example.org", "carol@example.org"]
    );
}

#[test]
fn generated_addresses_are_not_collected_from_old_or_new_mail() {
    let fx = server();
    fx.server.add_mailbox("Sent", Some(MailboxRole::Sent));
    fx.server.deliver_raw(
        "Sent",
        b"From: ada@example.com\r\nTo: 1axcpq7nnr5bmlac4594-ada=example.com@4516m.lists.example\r\nSubject: Bye\r\n\r\n",
        unseen(),
    );
    fx.server.deliver_raw(
        "INBOX",
        b"From: Login <no-reply-MyJu-0hnSTstv9hmBZEs8w@example.org>\r\nTo: ada@example.com\r\nCc: bob@example.org\r\nSubject: Code\r\n\r\nhi",
        unseen(),
    );
    let rig = Rig::new(fx);
    assert_eq!(addresses_of(&contacts(&rig)), ["bob@example.org"]);

    rig.fx.server.deliver_raw(
        "Sent",
        b"From: ada@example.com\r\nTo: unsub+AUVXJ5I2WFV2KCRXYCJC@reply.example\r\nSubject: Bye\r\n\r\n",
        unseen(),
    );
    rig.fx.server.deliver_raw(
        "INBOX",
        b"From: Carol <carol@example.org>\r\nTo: ada@example.com, reply+550e8400-e29b-41d4-a716-446655440000@example.org\r\nSubject: Two\r\n\r\nhi",
        unseen(),
    );
    rig.sync();
    assert_eq!(
        addresses_of(&contacts(&rig)),
        ["bob@example.org", "carol@example.org"]
    );
}

#[test]
fn a_request_to_leave_a_list_is_no_correspondence() {
    let mut fx = server();
    fx.server.add_mailbox("Sent", Some(MailboxRole::Sent));
    fx.storage
        .insert_contact(&stored(0, "Press", "press@example.org", true, 3, Some(7)))
        .unwrap();
    let sent = |to: &str, subject: &str| {
        format!("From: Ada@Example.com\r\nTo: {to}\r\nSubject: {subject}\r\n\r\nhi").into_bytes()
    };
    for (to, subject) in [
        ("weekly@example.org", "unsubscribe"),
        ("daily@example.org", "Unsubscribe Daily News"),
        ("help@example.org", "Re: unsubscribe"),
        ("carol@example.org", "Unsubscribed users"),
    ] {
        fx.server.deliver_raw("Sent", &sent(to, subject), unseen());
    }
    // Somebody else asking the person is a sender like any other.
    fx.server.deliver_raw(
        "INBOX",
        b"From: dave@example.org\r\nTo: ada@example.com\r\nSubject: unsubscribe\r\n\r\nhi",
        unseen(),
    );
    let rig = Rig::new(fx);
    let expected = [
        "carol@example.org",
        "dave@example.org",
        "help@example.org",
        "press@example.org",
    ];
    assert_eq!(addresses_of(&contacts(&rig)), expected);

    // Nor does it count as mail exchanged with somebody known.
    rig.fx
        .server
        .deliver_raw("Sent", &sent("press@example.org", "unsubscribe"), unseen());
    rig.sync();
    assert_eq!(addresses_of(&contacts(&rig)), expected);
    assert_eq!(named(&rig, "Press").uses, 3);
}

#[test]
fn a_generated_address_restored_by_name_is_collected() {
    let mut fx = server();
    fx.server.add_mailbox("Sent", Some(MailboxRole::Sent));
    fx.server.deliver_raw(
        "Sent",
        b"From: ada@example.com\r\nTo: unsubscribe@lists.example, unsub+x@lists.example\r\nSubject: unsubscribe\r\n\r\n",
        unseen(),
    );
    fx.storage
        .forget_addresses(&["unsubscribe@lists.example".to_owned()])
        .unwrap();
    let rig = Rig::new(fx);
    assert!(contacts(&rig).is_empty());
    rig.engine
        .execute(Command::RestoreForgottenAddresses {
            addresses: vec!["unsubscribe@lists.example".to_owned()],
        })
        .unwrap();
    assert_eq!(addresses_of(&contacts(&rig)), ["unsubscribe@lists.example"]);
}

#[test]
fn history_scans_every_batch_until_it_is_caught_up() {
    let fx = server();
    let account = fx.configured_account("ada@example.com").id;
    let total = CONTACT_SCAN_BATCH + 5;
    for index in 0..total {
        fx.server.deliver_raw(
            "INBOX",
            format!(
                "From: P{index} <p{index}@example.org>\r\nTo: ada@example.com\r\nSubject: M{index}\r\n\r\nhi"
            )
            .as_bytes(),
            unseen(),
        );
    }
    let release = fx.server.hold_next_connect();
    let engine = Engine::new(fx.services(), manual_sync(300));
    let events = engine.subscribe();
    release.send(()).unwrap();
    let rig = Rig {
        fx,
        engine,
        events,
        account,
    };
    rig.until(is_idle);
    let found = contacts(&rig);
    assert_eq!(found.len(), usize::try_from(total).unwrap_or(usize::MAX));
    assert_eq!(
        found
            .iter()
            .filter(|contact| contact.collected && contact.uses == 1)
            .count(),
        usize::try_from(total).unwrap_or(usize::MAX)
    );
    assert_eq!(
        rig.fx.storage.contact_scan_cursor(rig.account).unwrap(),
        MessageId::new(i64::from(total))
    );
}
