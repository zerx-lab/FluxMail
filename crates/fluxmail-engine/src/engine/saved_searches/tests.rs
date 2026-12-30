use fluxmail_proto::{
    Command, Event, Failure, FailureKind, MailboxRole, Query, Response, SavedSearch, SavedSearchId,
    Search, SearchCriteria, SearchCursor, SearchScope,
};

use crate::Error;
use crate::engine::rig::{Rig, server};

fn start() -> Rig {
    Rig::new(server())
}

fn search(text: &str) -> Search {
    Search {
        scope: SearchScope::Role(MailboxRole::Inbox),
        criteria: SearchCriteria {
            text: Some(text.to_owned()),
            unread: Some(true),
            attachment_type: Some("application/pdf".to_owned()),
            ..SearchCriteria::default()
        },
        remote: false,
        limit: 25,
        cursor: None,
    }
}

fn add(rig: &Rig, name: &str, search: Search) -> Result<(), Error> {
    rig.engine.execute(Command::AddSavedSearch {
        name: name.to_owned(),
        search,
    })
}

fn changed(rig: &Rig) -> Vec<SavedSearch> {
    match rig.until(|event| matches!(event, Event::SavedSearchesChanged(_))) {
        Event::SavedSearchesChanged(saved) => saved,
        event => panic!("{event:?}"),
    }
}

fn listed(rig: &Rig) -> Vec<SavedSearch> {
    match rig.engine.query(Query::SavedSearches).unwrap() {
        Response::SavedSearches(saved) => saved,
        response => panic!("{response:?}"),
    }
}

fn names(saved: &[SavedSearch]) -> Vec<&str> {
    saved.iter().map(|saved| saved.name.as_str()).collect()
}

#[test]
fn removing_an_account_removes_the_searches_of_it_and_says_so_once() {
    let rig = start();
    add(&rig, "mine", {
        Search {
            scope: SearchScope::Account(rig.account),
            ..search("mine")
        }
    })
    .unwrap();
    add(&rig, "inboxes", search("inboxes")).unwrap();
    rig.drain();

    rig.engine
        .execute(Command::RemoveAccount { id: rig.account })
        .unwrap();

    let events: Vec<Event> = rig
        .drain()
        .into_iter()
        .filter(|event| {
            matches!(
                event,
                Event::AccountRemoved { .. } | Event::SavedSearchesChanged(_)
            )
        })
        .collect();
    let [
        Event::AccountRemoved { .. },
        Event::SavedSearchesChanged(saved),
    ] = &events[..]
    else {
        panic!("{events:?}");
    };
    assert_eq!(names(saved), ["inboxes"]);
    assert_eq!(names(&listed(&rig)), ["inboxes"]);
}

#[test]
fn an_account_goes_although_a_saved_search_cannot_be_read() {
    let rig = start();
    rig.fx.storage.fail_saved_searches();
    rig.engine
        .execute(Command::RemoveAccount { id: rig.account })
        .unwrap();
    rig.until(|event| matches!(event, Event::AccountRemoved { .. }));
}

#[test]
fn removing_an_account_announces_its_calendars_only_when_it_had_one() {
    for invited in [true, false] {
        let rig = start();
        if invited {
            crate::storage::Storage::insert_calendar(
                &mut rig.fx.storage.clone(),
                "Invitations",
                fluxmail_proto::KeywordHue::Blue,
                fluxmail_proto::CalendarKind::Invitations,
                Some(rig.account),
                true,
            )
            .unwrap();
        }
        rig.drain();
        rig.engine
            .execute(Command::RemoveAccount { id: rig.account })
            .unwrap();
        let events = rig.drain();
        let said = |wanted: &Event| events.contains(wanted);
        assert_eq!(said(&Event::CalendarsChanged), invited, "{events:?}");
        assert_eq!(said(&Event::CalendarEventsChanged), invited, "{events:?}");
    }
}

#[test]
fn saved_searches_are_added_listed_by_name_changed_and_removed_with_an_event_each() {
    let rig = start();
    assert!(listed(&rig).is_empty());
    rig.drain();

    add(&rig, "  zebra  ", search("z")).unwrap();
    assert_eq!(names(&changed(&rig)), ["zebra"]);
    add(&rig, "Apple", search("apple")).unwrap();
    add(&rig, "mango", search("mango")).unwrap();
    // Regardless of case, then by name.
    assert_eq!(names(&changed(&rig)), ["Apple", "zebra"]);
    assert_eq!(names(&changed(&rig)), ["Apple", "mango", "zebra"]);
    let saved = listed(&rig);
    assert_eq!(names(&saved), ["Apple", "mango", "zebra"]);
    assert_eq!(saved[0].search, search("apple"));

    let mango = saved[1].id;
    rig.engine
        .execute(Command::UpdateSavedSearch {
            id: mango,
            name: "Zulu".to_owned(),
            search: search("zulu"),
        })
        .unwrap();
    let after_update = changed(&rig);
    assert_eq!(names(&after_update), ["Apple", "zebra", "Zulu"]);
    assert_eq!(after_update[2].id, mango);
    assert_eq!(after_update[2].search, search("zulu"));
    assert_eq!(listed(&rig), after_update);

    rig.engine
        .execute(Command::RemoveSavedSearch { id: mango })
        .unwrap();
    assert_eq!(names(&changed(&rig)), ["Apple", "zebra"]);
    assert_eq!(names(&listed(&rig)), ["Apple", "zebra"]);
}

#[test]
fn a_saved_search_keeps_no_cursor() {
    let rig = start();
    let mut paged = search("invoice");
    paged.cursor = Some(SearchCursor::after(&{
        // Any message of the account will do: only its date and id matter.
        rig.fx
            .server
            .deliver("INBOX", "Anything", crate::testing::seen());
        rig.sync();
        let inbox = rig.mailbox("INBOX").id;
        rig.messages(inbox).remove(0)
    }));
    add(&rig, "Invoices", paged).unwrap();
    assert_eq!(listed(&rig)[0].search.cursor, None);
}

#[test]
fn a_name_is_trimmed_unique_regardless_of_case_and_never_empty() {
    let rig = start();
    add(&rig, "Invoices", search("invoice")).unwrap();
    rig.drain();

    let error = add(&rig, "  invoices ", search("other")).unwrap_err();
    assert!(matches!(error, Error::SavedSearchExists(_)), "{error:?}");
    assert_eq!(Failure::from(error).kind, FailureKind::Conflict);

    for bad in ["", "   ", "two\nlines", &"x".repeat(257)] {
        let error = add(&rig, bad, search("x")).unwrap_err();
        assert!(
            matches!(error, Error::InvalidSearch(_)),
            "{bad:?}: {error:?}"
        );
        assert_eq!(Failure::from(error).kind, FailureKind::InvalidInput);
    }

    // Renaming to another's name is a conflict; to its own name in other
    // case is fine.
    add(&rig, "Receipts", search("receipt")).unwrap();
    let receipts = listed(&rig)[1].id;
    let error = rig
        .engine
        .execute(Command::UpdateSavedSearch {
            id: receipts,
            name: "INVOICES".to_owned(),
            search: search("receipt"),
        })
        .unwrap_err();
    assert!(matches!(error, Error::SavedSearchExists(_)), "{error:?}");
    rig.engine
        .execute(Command::UpdateSavedSearch {
            id: receipts,
            name: "RECEIPTS".to_owned(),
            search: search("receipt"),
        })
        .unwrap();
    assert_eq!(names(&listed(&rig)), ["Invoices", "RECEIPTS"]);
}

#[test]
fn changing_or_removing_a_saved_search_that_is_gone_is_not_found_and_silent() {
    let rig = start();
    rig.drain();
    let gone = SavedSearchId::new(99);

    for command in [
        Command::UpdateSavedSearch {
            id: gone,
            name: "x".to_owned(),
            search: search("x"),
        },
        Command::RemoveSavedSearch { id: gone },
    ] {
        let error = rig.engine.execute(command).unwrap_err();
        assert!(
            matches!(error, Error::SavedSearchNotFound(id) if id == gone),
            "{error:?}"
        );
        assert_eq!(Failure::from(error).kind, FailureKind::NotFound);
    }
    assert!(
        rig.drain()
            .iter()
            .all(|event| !matches!(event, Event::SavedSearchesChanged(_)))
    );
}

#[test]
fn a_saved_search_runs_as_a_search_and_survives_a_restart() {
    let rig = start();
    rig.fx
        .server
        .deliver("INBOX", "Invoice", crate::testing::unseen());
    rig.fx
        .server
        .deliver("Archive", "Invoice old", crate::testing::unseen());
    rig.sync();
    let mut invoices = search("");
    invoices.criteria = SearchCriteria {
        subject: Some("invoice".to_owned()),
        ..SearchCriteria::default()
    };
    add(&rig, "Unread invoices", invoices.clone()).unwrap();

    let rig = rig.restart();
    let saved = listed(&rig);
    assert_eq!(names(&saved), ["Unread invoices"]);
    let Response::Search(found) = rig
        .engine
        .query(Query::Search(saved[0].search.clone()))
        .unwrap()
    else {
        panic!("not a search result");
    };
    let subjects: Vec<&str> = found.messages.iter().map(|m| m.subject.as_str()).collect();
    assert_eq!(subjects, ["Invoice"]);
}
