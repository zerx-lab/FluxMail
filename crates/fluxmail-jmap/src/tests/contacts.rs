//! The account's contacts (RFC 9610) as the engine's address book session:
//! what a first sync and a later one see, and what an upload does to the
//! server's card.

use fluxmail_engine::vcard::VCard;
use fluxmail_engine::{
    AddressBookSession, BookChanges, BookState, Condition, RemoteCard, Removed, StoreConnector,
    Stored,
};
use serde_json::{Value, json};

use super::fake::Fake;
use super::login;
use crate::JmapConnector;

const BOOK: &str = "b1/";

fn open(fake: &Fake) -> Box<dyn AddressBookSession> {
    JmapConnector::plain_http()
        .address_book(&fake.session_url(), &login())
        .expect("sign in")
}

/// A server with contacts and the default address book `b1`.
fn server() -> Fake {
    let fake = Fake::start();
    fake.with(|model| {
        model.config.contacts = true;
        model.contacts.add_book("b1", "Contacts", true);
    });
    fake
}

fn card(uid: &str, name: &str, email: &str) -> Value {
    json!({
        "@type": "Card", "version": "1.0", "uid": uid,
        "addressBookIds": { "b1": true },
        "name": { "@type": "Name", "full": name },
        "emails": { "e1": { "@type": "EmailAddress", "address": email } },
    })
}

fn vcard(uid: &str, name: &str, email: &str) -> String {
    format!(
        "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:{uid}\r\nFN:{name}\r\nEMAIL:{email}\r\nEND:VCARD\r\n"
    )
}

fn hrefs(entries: &[fluxmail_engine::RemoteEntry]) -> Vec<&str> {
    let mut hrefs: Vec<&str> = entries.iter().map(|entry| entry.href.as_str()).collect();
    hrefs.sort_unstable();
    hrefs
}

fn full(changes: BookChanges) -> (BookState, Vec<fluxmail_engine::RemoteEntry>) {
    match changes {
        BookChanges::Full { state, entries } => (state, entries),
        other => panic!("not a full listing: {other:?}"),
    }
}

fn fetch_one(session: &mut dyn AddressBookSession, id: &str) -> RemoteCard {
    session
        .fetch(BOOK, &[id.to_owned()])
        .unwrap()
        .cards
        .into_iter()
        .next()
        .expect("the card")
}

fn sets(fake: &Fake) -> usize {
    fake.api_requests()
        .iter()
        .flat_map(|request| request.methods())
        .filter(|method| method == "ContactCard/set")
        .count()
}

#[test]
fn a_server_without_contacts_has_no_address_books() {
    let fake = Fake::start();
    let mut session = open(&fake);
    assert!(session.address_books().unwrap().is_empty());
    // Mail is not asked about contacts.
    assert!(fake.api_requests().iter().all(|request| {
        request
            .methods()
            .iter()
            .all(|m| !m.starts_with("AddressBook/"))
    }));
}

#[test]
fn address_books_are_listed_with_the_default_first() {
    let fake = server();
    fake.with(|model| {
        model.contacts.add_book("a0", "Archive", false);
        model.contacts.add_book("c9", "", false);
    });
    let books = open(&fake).address_books().unwrap();
    let listed: Vec<(&str, &str)> = books
        .iter()
        .map(|book| (book.href.as_str(), book.name.as_str()))
        .collect();
    assert_eq!(
        listed,
        [("b1/", "Contacts"), ("a0/", "Archive"), ("c9/", "c9")]
    );
}

#[test]
fn a_first_sync_lists_every_card_of_the_book_and_fetch_hands_over_vcards() {
    let fake = server();
    fake.with(|model| {
        model.contacts.add_book("b2", "Other", false);
        model
            .contacts
            .put_card("c1", card("urn:uuid:AAA", "Ada King", "ada@example.org"));
        model
            .contacts
            .put_card("c2", card("urn:uuid:BBB", "Bob", "bob@example.org"));
        let mut elsewhere = card("urn:uuid:CCC", "Cy", "cy@example.org");
        elsewhere["addressBookIds"] = json!({ "b2": true });
        model.contacts.put_card("c3", elsewhere);
    });
    let mut session = open(&fake);

    let (state, entries) = full(session.changes(BOOK, &BookState::default()).unwrap());
    assert_eq!(hrefs(&entries), ["c1", "c2"]);
    assert!(state.sync_token.is_some());
    assert_eq!(state.ctag, None);

    let fetched = session
        .fetch(BOOK, &["c1".to_owned(), "c2".to_owned()])
        .unwrap()
        .cards;
    assert_eq!(fetched.len(), 2);
    let ada = fetched.iter().find(|card| card.href == "c1").unwrap();
    let parsed = VCard::parse_all(&ada.vcard).unwrap().remove(0);
    assert_eq!(parsed.uid().as_deref(), Some("urn:uuid:AAA"));
    let fields = parsed.fields();
    assert_eq!(fields.name, "Ada King");
    assert_eq!(fields.emails[0].address, "ada@example.org");
    // The tag the listing gave is the one the fetched card has.
    let listed = entries.iter().find(|entry| entry.href == "c1").unwrap();
    assert_eq!(listed.etag, ada.etag);
    // A card that does not exist is left out.
    assert!(
        session
            .fetch(BOOK, &["nope".to_owned()])
            .unwrap()
            .cards
            .is_empty()
    );
}

#[test]
fn a_listing_pages_through_a_server_that_caps_queries() {
    let fake = server();
    fake.with(|model| {
        model.config.max_query_limit = Some(2);
        for n in 1..=5 {
            model.contacts.put_card(
                &format!("c{n}"),
                card(
                    &format!("u{n}"),
                    &format!("P{n}"),
                    &format!("p{n}@example.org"),
                ),
            );
        }
    });
    let (_, entries) = full(open(&fake).changes(BOOK, &BookState::default()).unwrap());
    assert_eq!(hrefs(&entries), ["c1", "c2", "c3", "c4", "c5"]);

    // A card removed between two pages moves the rest up by one: none of
    // them may be passed over.
    fake.with(|model| model.contacts.removed_between_pages = Some("c1".into()));
    let (_, entries) = full(open(&fake).changes(BOOK, &BookState::default()).unwrap());
    assert_eq!(hrefs(&entries), ["c2", "c3", "c4", "c5"]);
}

#[test]
fn a_later_sync_sees_only_what_changed() {
    let fake = server();
    fake.with(|model| {
        model.contacts.add_book("b2", "Other", false);
        model
            .contacts
            .put_card("c1", card("u1", "One", "1@example.org"));
        model
            .contacts
            .put_card("c2", card("u2", "Two", "2@example.org"));
        model
            .contacts
            .put_card("c3", card("u3", "Three", "3@example.org"));
    });
    let mut session = open(&fake);
    let (state, before) = full(session.changes(BOOK, &BookState::default()).unwrap());
    let etag_of = |href: &str| {
        before
            .iter()
            .find(|entry| entry.href == href)
            .unwrap()
            .etag
            .clone()
    };

    assert_eq!(
        session.changes(BOOK, &state).unwrap(),
        BookChanges::Unchanged
    );

    fake.with(|model| {
        model
            .contacts
            .put_card("c4", card("u4", "Four", "4@example.org"));
        model
            .contacts
            .put_card("c2", card("u2", "Two Renamed", "2@example.org"));
        model.contacts.remove_card("c3");
        // Moved to another book: gone from this one.
        let mut moved = card("u1", "One", "1@example.org");
        moved["addressBookIds"] = json!({ "b2": true });
        model.contacts.put_card("c1", moved);
    });
    let BookChanges::Delta {
        state: next,
        changed,
        removed,
    } = session.changes(BOOK, &state).unwrap()
    else {
        panic!("not a delta");
    };
    assert_eq!(hrefs(&changed), ["c2", "c4"]);
    assert_ne!(
        changed.iter().find(|e| e.href == "c2").unwrap().etag,
        etag_of("c2")
    );
    let mut removed = removed;
    removed.sort();
    assert_eq!(removed, ["c1", "c3"]);
    assert_ne!(next.sync_token, state.sync_token);

    // The cards the delta named come without another read.
    let before_gets = fake.api_requests().len();
    let fetched = session
        .fetch(BOOK, &["c2".to_owned(), "c4".to_owned()])
        .unwrap()
        .cards;
    assert_eq!(fetched.len(), 2);
    assert_eq!(fake.api_requests().len(), before_gets);

    assert_eq!(
        session.changes(BOOK, &next).unwrap(),
        BookChanges::Unchanged
    );
}

#[test]
fn changes_come_in_pieces_when_the_server_splits_them() {
    let fake = server();
    let mut session = open(&fake);
    let (state, _) = full(session.changes(BOOK, &BookState::default()).unwrap());
    fake.with(|model| {
        for n in 1..=250 {
            model.contacts.put_card(
                &format!("c{n:03}"),
                card(&format!("u{n}"), "P", "p@example.org"),
            );
        }
    });
    let BookChanges::Delta { changed, .. } = session.changes(BOOK, &state).unwrap() else {
        panic!("not a delta");
    };
    assert_eq!(changed.len(), 250);
}

#[test]
fn a_state_the_server_cannot_calculate_from_lists_the_book_again() {
    let fake = server();
    fake.with(|model| {
        model
            .contacts
            .put_card("c1", card("u1", "One", "1@example.org"));
        model
            .contacts
            .put_card("c2", card("u2", "Two", "2@example.org"));
    });
    let mut session = open(&fake);
    let (state, _) = full(session.changes(BOOK, &BookState::default()).unwrap());
    fake.with(|model| {
        model.contacts.remove_card("c1");
        model
            .contacts
            .put_card("c3", card("u3", "Three", "3@example.org"));
        model.contacts.forget_history();
    });
    let (next, entries) = full(session.changes(BOOK, &state).unwrap());
    assert_eq!(hrefs(&entries), ["c2", "c3"]);
    assert_ne!(next.sync_token, state.sync_token);
    // The listing is a base for the next delta.
    assert_eq!(
        session.changes(BOOK, &next).unwrap(),
        BookChanges::Unchanged
    );
}

#[test]
fn a_new_card_is_made_in_the_book_and_the_server_names_it() {
    let fake = server();
    let mut session = open(&fake);
    let stored = session
        .put(
            "b1/ada.vcf",
            &vcard("urn:uuid:AAA", "Ada King", "ada@example.org"),
            &Condition::Create,
        )
        .unwrap();
    let Stored::Saved {
        href: Some(href),
        etag: Some(etag),
    } = stored
    else {
        panic!("not saved with an id: {stored:?}");
    };
    let made = fake
        .with(|model| model.contacts.card(&href).cloned())
        .unwrap();
    assert_eq!(made["uid"], "urn:uuid:AAA");
    assert_eq!(made["addressBookIds"], json!({ "b1": true }));
    assert_eq!(made["name"]["full"], "Ada King");
    assert_eq!(made["emails"].as_object().unwrap().len(), 1);
    assert_eq!(fetch_one(&mut *session, &href).etag, etag);

    // The same upload again (its answer was lost) finds that card.
    let mut retry = || {
        session
            .put(
                "b1/ada.vcf",
                &vcard("urn:uuid:AAA", "Ada King", "ada@example.org"),
                &Condition::Create,
            )
            .unwrap()
    };
    assert_eq!(
        retry(),
        Stored::Saved {
            href: Some(href.clone()),
            etag: Some(etag),
        }
    );
    assert_eq!(sets(&fake), 1);

    // Changed on another device before the retry, it is left alone.
    fake.with(|model| {
        model.contacts.put_card(
            &href,
            card("urn:uuid:AAA", "Ada Elsewhere", "ada@example.org"),
        );
    });
    assert_eq!(
        retry(),
        Stored::Conflict {
            href: Some(href.clone())
        }
    );
    assert_eq!(sets(&fake), 1);
    assert_eq!(fake.with(|model| model.contacts.count()), 1);
    assert_eq!(
        fake.with(|model| model.contacts.card(&href).cloned())
            .unwrap()["name"]["full"],
        "Ada Elsewhere"
    );
}

#[test]
fn an_edit_changes_what_it_names_and_keeps_the_rest_of_the_card() {
    let fake = server();
    fake.with(|model| {
        let mut rich = card("urn:uuid:AAA", "Ada King", "ada@example.org");
        rich["emails"]["e1"]["pref"] = json!(1);
        rich["emails"]["e1"]["contexts"] = json!({ "work": true });
        rich["preferredLanguages"] = json!({ "en": { "pref": 1 } });
        rich["nicknames"] =
            json!({ "n1": { "name": "Countess", "contexts": { "private": true } } });
        rich["phones"] = json!({ "p1": { "number": "+44 1", "features": { "mobile": true } } });
        model.contacts.put_card("c1", rich);
    });
    let mut session = open(&fake);
    let held = fetch_one(&mut *session, "c1");
    // The engine edits the vCard it has: a new name and a second address.
    let edited = held
        .vcard
        .replace("FN:Ada King", "FN:Ada Byron")
        .replace("END:VCARD", "EMAIL;TYPE=home:ada@home.example\r\nEND:VCARD");
    assert_ne!(edited, held.vcard);
    let stored = session
        .put("c1", &edited, &Condition::Match(held.etag.clone()))
        .unwrap();
    let now = fake
        .with(|model| model.contacts.card("c1").cloned())
        .unwrap();
    let Stored::Saved { href: None, etag } = stored else {
        panic!("not saved: {stored:?}");
    };
    assert_eq!(etag, Some(fetch_one(&mut *session, "c1").etag));

    assert_eq!(now["name"]["full"], "Ada Byron");
    assert_eq!(now["emails"]["e1"]["pref"], 1);
    assert_eq!(now["emails"]["e1"]["contexts"], json!({ "work": true }));
    assert_eq!(now["emails"].as_object().unwrap().len(), 2);
    // What the address book does not model stays.
    assert_eq!(now["preferredLanguages"], json!({ "en": { "pref": 1 } }));
    assert_eq!(
        now["nicknames"]["n1"]["contexts"],
        json!({ "private": true })
    );
    assert_eq!(now["phones"]["p1"]["features"], json!({ "mobile": true }));
    assert_eq!(now["uid"], "urn:uuid:AAA");
}

#[test]
fn an_edit_that_changes_nothing_sends_nothing() {
    let fake = server();
    fake.with(|model| {
        model
            .contacts
            .put_card("c1", card("urn:uuid:AAA", "Ada", "ada@example.org"));
    });
    let mut session = open(&fake);
    let held = fetch_one(&mut *session, "c1");
    let stored = session
        .put("c1", &held.vcard, &Condition::Match(held.etag.clone()))
        .unwrap();
    assert_eq!(
        stored,
        Stored::Saved {
            href: None,
            etag: Some(held.etag)
        }
    );
    assert_eq!(sets(&fake), 0);
}

#[test]
fn an_edit_of_a_card_somebody_else_changed_is_a_conflict() {
    let fake = server();
    fake.with(|model| {
        model
            .contacts
            .put_card("c1", card("urn:uuid:AAA", "Ada", "ada@example.org"));
    });
    let mut session = open(&fake);
    let held = fetch_one(&mut *session, "c1");
    fake.with(|model| {
        model.contacts.put_card(
            "c1",
            card("urn:uuid:AAA", "Ada Elsewhere", "ada@example.org"),
        );
    });
    let edited = held.vcard.replace("FN:Ada", "FN:Ada Mine");
    assert_eq!(
        session
            .put("c1", &edited, &Condition::Match(held.etag))
            .unwrap(),
        Stored::Conflict { href: None }
    );
    assert_eq!(
        fake.with(|model| model.contacts.card("c1").cloned())
            .unwrap()["name"]["full"],
        "Ada Elsewhere"
    );
    assert_eq!(sets(&fake), 0);
}

#[test]
fn an_edit_of_a_card_that_is_gone_is_a_conflict() {
    let fake = server();
    fake.with(|model| {
        model
            .contacts
            .put_card("c1", card("urn:uuid:AAA", "Ada", "ada@example.org"));
    });
    let mut session = open(&fake);
    let held = fetch_one(&mut *session, "c1");
    fake.with(|model| model.contacts.remove_card("c1"));
    assert_eq!(
        session
            .put(
                "c1",
                &held.vcard.replace("FN:Ada", "FN:Ada B"),
                &Condition::Match(held.etag)
            )
            .unwrap(),
        Stored::Conflict { href: None }
    );
}

#[test]
fn a_write_the_server_refused_for_a_moved_state_is_tried_again() {
    let fake = server();
    fake.with(|model| {
        model
            .contacts
            .put_card("c1", card("urn:uuid:AAA", "Ada", "ada@example.org"));
    });
    let mut session = open(&fake);
    let held = fetch_one(&mut *session, "c1");
    fake.with(|model| model.contacts.race = Some("c1".to_owned()));
    let stored = session
        .put(
            "c1",
            &held.vcard.replace("FN:Ada", "FN:Ada B"),
            &Condition::Match(held.etag),
        )
        .unwrap();
    assert!(matches!(stored, Stored::Saved { .. }), "{stored:?}");
    assert_eq!(
        fake.with(|model| model.contacts.card("c1").cloned())
            .unwrap()["name"]["full"],
        "Ada B"
    );
    // Both asked, the first under the state that had moved.
    assert_eq!(sets(&fake), 2);
}

#[test]
fn a_card_is_deleted_only_while_it_is_the_version_the_engine_has() {
    let fake = server();
    fake.with(|model| {
        model
            .contacts
            .put_card("c1", card("u1", "One", "1@example.org"));
        model
            .contacts
            .put_card("c2", card("u2", "Two", "2@example.org"));
    });
    let mut session = open(&fake);
    let (_, entries) = full(session.changes(BOOK, &BookState::default()).unwrap());
    let etag_of = |href: &str| {
        entries
            .iter()
            .find(|e| e.href == href)
            .unwrap()
            .etag
            .clone()
    };

    assert_eq!(
        session.delete("c1", &etag_of("c1")).unwrap(),
        Removed::Removed
    );
    assert!(fake.with(|model| model.contacts.card("c1").is_none()));
    assert_eq!(
        session.delete("c1", &etag_of("c1")).unwrap(),
        Removed::Missing
    );

    fake.with(|model| {
        model
            .contacts
            .put_card("c2", card("u2", "Two Elsewhere", "2@example.org"))
    });
    assert_eq!(
        session.delete("c2", &etag_of("c2")).unwrap(),
        Removed::Conflict
    );
    assert!(fake.with(|model| model.contacts.card("c2").is_some()));
}

#[test]
fn a_group_is_a_card_of_kind_group_with_its_members() {
    let fake = server();
    fake.with(|model| {
        model
            .contacts
            .put_card("c1", card("urn:uuid:AAA", "Ada", "a@example.org"));
        model
            .contacts
            .put_card("c2", card("bbb", "Bea", "b@example.org"));
        model
            .contacts
            .put_card("c3", card("urn:uuid:CCC", "Cy", "c@example.org"));
        model.contacts.put_card(
            "g1",
            json!({
                "@type": "Card", "version": "1.0", "uid": "urn:uuid:GGG", "kind": "group",
                "addressBookIds": { "b1": true },
                "name": { "full": "Team" },
                "members": { "urn:uuid:AAA": true, "bbb": true },
            }),
        );
    });
    let mut session = open(&fake);
    let held = fetch_one(&mut *session, "g1");
    let parsed = VCard::parse_all(&held.vcard).unwrap().remove(0);
    assert!(parsed.is_group());
    assert_eq!(parsed.members(), ["aaa", "bbb"]);

    // Edited here: one member leaves and one joins, listed by the `uid` of
    // its card.
    let mut edited = parsed;
    edited.set_members(&["aaa".to_owned(), "ccc".to_owned()], 0);
    let stored = session
        .put(
            "g1",
            &edited.serialize(),
            &Condition::Match(held.etag.clone()),
        )
        .unwrap();
    assert!(
        matches!(stored, Stored::Saved { href: None, .. }),
        "{stored:?}"
    );
    let now = fake
        .with(|model| model.contacts.card("g1").cloned())
        .unwrap();
    assert_eq!(now["kind"], "group");
    assert_eq!(
        now["members"],
        json!({ "urn:uuid:AAA": true, "urn:uuid:CCC": true })
    );
}

/// A group `g1` named Team that lists `members`, beside the cards `c1`
/// (`urn:uuid:AAA`) and `c3` (`urn:uuid:CCC`).
fn team(members: Value) -> Fake {
    let fake = server();
    fake.with(|model| {
        model
            .contacts
            .put_card("c1", card("urn:uuid:AAA", "Ada", "a@example.org"));
        model
            .contacts
            .put_card("c3", card("urn:uuid:CCC", "Cy", "c@example.org"));
        model.contacts.put_card(
            "g1",
            json!({
                "@type": "Card", "version": "1.0", "uid": "urn:uuid:GGG", "kind": "group",
                "addressBookIds": { "b1": true },
                "name": { "full": "Team" },
                "members": members,
            }),
        );
    });
    fake
}

fn group_vcard(name: &str, members: &[&str]) -> String {
    let members: Vec<String> = members.iter().map(|member| (*member).to_owned()).collect();
    VCard::new_group("urn:uuid:GGG", name, &members, 0).serialize()
}

#[test]
fn members_listed_by_normalized_keys_are_removed_and_relisted_by_uid() {
    // Keys an earlier FluxMail wrote, one of them beside the right one.
    let fake = team(json!({ "aaa": true, "ccc": true, "urn:uuid:CCC": true }));
    let mut session = open(&fake);
    let held = fetch_one(&mut *session, "g1");
    let stored = session
        .put(
            "g1",
            &group_vcard("Team", &["ccc"]),
            &Condition::Match(held.etag),
        )
        .unwrap();
    assert!(matches!(stored, Stored::Saved { .. }), "{stored:?}");
    let now = fake
        .with(|model| model.contacts.card("g1").cloned())
        .unwrap();
    assert_eq!(now["members"], json!({ "urn:uuid:CCC": true }));
}

#[test]
fn a_member_without_a_card_is_held_back_and_not_dropped_silently() {
    let fake = team(json!({ "urn:uuid:AAA": true }));
    let mut session = open(&fake);
    let held = fetch_one(&mut *session, "g1");
    let text = group_vcard("Crew", &["aaa", "zzz"]);
    // The rest goes up, and the engine is told to come back.
    let Stored::Partial {
        href: None,
        etag: Some(etag),
        error,
    } = session
        .put("g1", &text, &Condition::Match(held.etag))
        .unwrap()
    else {
        panic!("not partial");
    };
    assert!(error.is_refusal(), "{error:?}");
    let group = || {
        fake.with(|model| model.contacts.card("g1").cloned())
            .unwrap()
    };
    assert_eq!(group()["name"]["full"], "Crew");
    assert_eq!(group()["members"], json!({ "urn:uuid:AAA": true }));

    // With nothing else left to write, the upload is refused.
    let error = session
        .put("g1", &text, &Condition::Match(etag.clone()))
        .unwrap_err();
    assert!(error.is_refusal(), "{error:?}");

    // Once the member has a card it joins.
    fake.with(|model| {
        model
            .contacts
            .put_card("c9", card("urn:uuid:ZZZ", "Zed", "z@example.org"));
    });
    let stored = session.put("g1", &text, &Condition::Match(etag)).unwrap();
    assert!(matches!(stored, Stored::Saved { .. }), "{stored:?}");
    assert_eq!(
        group()["members"],
        json!({ "urn:uuid:AAA": true, "urn:uuid:ZZZ": true })
    );
}

#[test]
fn a_new_group_with_a_member_without_a_card_is_partly_saved() {
    let fake = server();
    fake.with(|model| {
        model
            .contacts
            .put_card("c1", card("urn:uuid:AAA", "Ada", "a@example.org"));
    });
    let mut session = open(&fake);
    let text = group_vcard("Team", &["aaa", "zzz"]);
    let Stored::Partial {
        href: Some(href), ..
    } = session
        .put("b1/team.vcf", &text, &Condition::Create)
        .unwrap()
    else {
        panic!("not partial");
    };
    let made = fake
        .with(|model| model.contacts.card(&href).cloned())
        .unwrap();
    assert_eq!(made["members"], json!({ "urn:uuid:AAA": true }));
    // The answer was lost and the same upload runs again: still not complete.
    let again = session
        .put("b1/team.vcf", &text, &Condition::Create)
        .unwrap();
    assert!(
        matches!(&again, Stored::Partial { href: Some(same), .. } if *same == href),
        "{again:?}"
    );

    // Once the member has a card the same upload adds it, but not to a group
    // that somebody has changed otherwise.
    fake.with(|model| {
        model
            .contacts
            .put_card("c9", card("urn:uuid:ZZZ", "Zed", "z@example.org"));
    });
    let renamed = group_vcard("Crew", &["aaa", "zzz"]);
    assert_eq!(
        session
            .put("b1/team.vcf", &renamed, &Condition::Create)
            .unwrap(),
        Stored::Conflict {
            href: Some(href.clone())
        }
    );
    let stored = session
        .put("b1/team.vcf", &text, &Condition::Create)
        .unwrap();
    assert!(
        matches!(&stored, Stored::Saved { href: Some(same), .. } if *same == href),
        "{stored:?}"
    );
    let now = fake
        .with(|model| model.contacts.card(&href).cloned())
        .unwrap();
    assert_eq!(
        now["members"],
        json!({ "urn:uuid:AAA": true, "urn:uuid:ZZZ": true })
    );
}

#[test]
fn a_member_on_a_later_page_is_not_passed_over_when_cards_move_up() {
    let fake = server();
    fake.with(|model| {
        model
            .contacts
            .put_card("c1", card("urn:uuid:AAA", "Ada", "a@example.org"));
        model
            .contacts
            .put_card("c3", card("urn:uuid:CCC", "Cy", "c@example.org"));
        model.config.max_query_limit = Some(1);
        // Removed after the first page, so the next card takes its place.
        model.contacts.removed_between_pages = Some("c1".into());
    });
    let mut session = open(&fake);

    let stored = session
        .put(
            "b1/team.vcf",
            &group_vcard("Team", &["ccc"]),
            &Condition::Create,
        )
        .unwrap();

    let Stored::Saved {
        href: Some(href), ..
    } = stored
    else {
        panic!("{stored:?}");
    };
    let made = fake
        .with(|model| model.contacts.card(&href).cloned())
        .unwrap();
    assert_eq!(made["members"], json!({ "urn:uuid:CCC": true }));
}

#[test]
fn a_new_group_is_made_as_a_group_card() {
    let fake = server();
    fake.with(|model| {
        model
            .contacts
            .put_card("c1", card("urn:uuid:AAA", "Ada", "a@example.org"));
    });
    let mut session = open(&fake);
    let text =
        fluxmail_engine::vcard::VCard::new_group("urn:uuid:GGG", "Team", &["aaa".to_owned()], 0)
            .serialize();
    let Stored::Saved {
        href: Some(href), ..
    } = session
        .put("b1/team.vcf", &text, &Condition::Create)
        .unwrap()
    else {
        panic!("not saved");
    };
    let made = fake
        .with(|model| model.contacts.card(&href).cloned())
        .unwrap();
    assert_eq!(made["kind"], "group");
    assert_eq!(made["members"], json!({ "urn:uuid:AAA": true }));
    assert_eq!(made["name"]["full"], "Team");
}
