//! The CardDAV connector against a scripted server on loopback HTTP.

mod fake;

use fluxmail_engine::{
    AddressBookConnector, AddressBookSession, BookChanges, BookState, Condition, Credential, Login,
    RemoteAddressBook, RemoteErrorKind, Removed, Stored,
};
use fluxmail_net::Network;

use self::fake::{BOOK, Dav, HOME};
use crate::CardDavConnector;

const PASSWORD: &str = "app password";

fn login() -> Login<'static> {
    Login {
        username: "ada",
        credential: Credential::Password(PASSWORD),
    }
}

fn open(url: &str) -> Box<dyn AddressBookSession> {
    CardDavConnector::plain_http()
        .connect(url, &login())
        .unwrap()
}

fn vcard(uid: &str, name: &str) -> String {
    format!("BEGIN:VCARD\r\nVERSION:3.0\r\nUID:{uid}\r\nFN:{name}\r\nEND:VCARD\r\n")
}

fn hrefs(changes: &BookChanges) -> Vec<String> {
    match changes {
        BookChanges::Full { entries, .. } => {
            entries.iter().map(|entry| entry.href.clone()).collect()
        }
        BookChanges::Delta { changed, .. } => {
            changed.iter().map(|entry| entry.href.clone()).collect()
        }
        BookChanges::Unchanged => Vec::new(),
    }
}

fn state_of(changes: &BookChanges) -> BookState {
    match changes {
        BookChanges::Full { state, .. } | BookChanges::Delta { state, .. } => state.clone(),
        BookChanges::Unchanged => panic!("no state: {changes:?}"),
    }
}

#[test]
fn discovery_finds_the_address_books_from_any_place_on_the_way() {
    let dav = Dav::start();
    let expected = vec![RemoteAddressBook {
        href: dav.book(),
        name: "Friends".to_owned(),
    }];

    // A bare server address: nothing is there, the well-known address
    // redirects to the service, the principal names the home.
    let books = open(&dav.url).address_books().unwrap();
    assert_eq!(books, expected);
    let log = dav.log();
    assert!(
        log.contains(&"PROPFIND /.well-known/carddav".to_owned()),
        "{log:?}"
    );
    assert!(
        log.contains(&"PROPFIND /dav/principals/ada/".to_owned()),
        "{log:?}"
    );

    // The service, the principal, the home and the book itself.
    for path in ["/dav/", "/dav/principals/ada/", HOME, BOOK] {
        let books = open(&format!("{}{path}", dav.url)).address_books().unwrap();
        assert_eq!(books, expected, "from {path}");
    }
}

#[test]
fn a_first_sync_lists_every_card_and_the_cards_are_read_in_batches() {
    let dav = Dav::start();
    let ada = vcard("ada", "Ada Lovelace");
    let grace = vcard("grace", "Grace Hopper");
    let ada_etag = dav.write("ada.vcf", &ada);
    dav.write("grace.vcf", &grace);
    let mut session = open(&dav.url);
    let book = dav.book();

    let changes = session.changes(&book, &BookState::default()).unwrap();
    let BookChanges::Full { state, entries } = &changes else {
        panic!("a first sync lists everything: {changes:?}");
    };
    assert!(state.sync_token.is_some());
    assert_eq!(entries.len(), 2);
    let entry = entries
        .iter()
        .find(|entry| entry.href == dav.card_url("ada.vcf"))
        .unwrap();
    assert_eq!(entry.etag, ada_etag);

    let cards = session
        .fetch(
            &book,
            &[dav.card_url("ada.vcf"), dav.card_url("missing.vcf")],
        )
        .unwrap()
        .cards;
    assert_eq!(cards.len(), 1, "a card that is not there is left out");
    assert_eq!(cards[0].href, dav.card_url("ada.vcf"));
    assert_eq!(cards[0].etag, ada_etag);
    assert_eq!(cards[0].vcard, ada);
}

#[test]
fn an_incremental_sync_gives_what_changed_and_what_went_away() {
    let dav = Dav::start();
    dav.write("ada.vcf", &vcard("ada", "Ada"));
    dav.write("grace.vcf", &vcard("grace", "Grace"));
    dav.write("alan.vcf", &vcard("alan", "Alan"));
    let mut session = open(&dav.url);
    let book = dav.book();
    let first = session.changes(&book, &BookState::default()).unwrap();
    let state = state_of(&first);

    let edited = dav.write("ada.vcf", &vcard("ada", "Ada King"));
    dav.write("edsger.vcf", &vcard("edsger", "Edsger"));
    dav.remove("grace.vcf");
    dav.clear_log();

    let changes = session.changes(&book, &state).unwrap();
    let BookChanges::Delta {
        state: next,
        changed,
        removed,
    } = &changes
    else {
        panic!("a known token gives a delta: {changes:?}");
    };
    let mut names = hrefs(&changes);
    names.sort();
    assert_eq!(names, [dav.card_url("ada.vcf"), dav.card_url("edsger.vcf")]);
    assert_eq!(
        changed
            .iter()
            .find(|entry| entry.href == dav.card_url("ada.vcf"))
            .unwrap()
            .etag,
        edited
    );
    assert_eq!(removed, &[dav.card_url("grace.vcf")]);
    assert_ne!(next.sync_token, state.sync_token);
    assert_eq!(
        dav.log(),
        ["REPORT /dav/books/ada/main/"],
        "a delta is one report, with no listing"
    );

    assert_eq!(
        session.changes(&book, next).unwrap(),
        BookChanges::Unchanged,
        "nothing changed since"
    );
}

/// A card the server cannot give is not a card that is gone: every way of
/// listing still names it, and fetching says it was not read.
#[test]
fn a_card_the_server_fails_on_is_listed_and_reported_unread() {
    for sync_collection in [true, false] {
        let dav = Dav::start();
        dav.write("ada.vcf", &vcard("ada", "Ada"));
        dav.write("grace.vcf", &vcard("grace", "Grace"));
        dav.break_card("ada.vcf");
        if !sync_collection {
            dav.without_sync_collection();
        }
        let mut session = open(&dav.url);
        let book = dav.book();

        let listed = session.changes(&book, &BookState::default()).unwrap();
        let mut names = hrefs(&listed);
        names.sort();
        assert_eq!(
            names,
            [dav.card_url("ada.vcf"), dav.card_url("grace.vcf")],
            "{listed:?}"
        );

        let fetched = session.fetch(&book, &names).unwrap();
        assert_eq!(fetched.unread, [dav.card_url("ada.vcf")]);
        let [grace] = fetched.cards.as_slice() else {
            panic!("the other card is read: {fetched:?}");
        };
        assert_eq!(grace.href, dav.card_url("grace.vcf"));
    }
}

/// A change to a failing card is in the delta as a change, not as a removal.
#[test]
fn a_failing_member_of_a_delta_is_not_a_removal() {
    let dav = Dav::start();
    dav.write("ada.vcf", &vcard("ada", "Ada"));
    let mut session = open(&dav.url);
    let book = dav.book();
    let state = state_of(&session.changes(&book, &BookState::default()).unwrap());

    dav.write("ada.vcf", &vcard("ada", "Ada King"));
    dav.break_card("ada.vcf");
    let changes = session.changes(&book, &state).unwrap();
    let BookChanges::Delta {
        changed, removed, ..
    } = &changes
    else {
        panic!("{changes:?}");
    };
    assert_eq!(removed, &[] as &[String]);
    assert_eq!(hrefs(&changes), [dav.card_url("ada.vcf")], "{changed:?}");
}

#[test]
fn a_card_that_fails_in_a_report_is_asked_for_alone() {
    let dav = Dav::start();
    let ada = vcard("ada", "Ada");
    dav.write("ada.vcf", &ada);
    dav.break_card_in_reports("ada.vcf");
    let mut session = open(&dav.url);

    let fetched = session
        .fetch(&dav.book(), &[dav.card_url("ada.vcf")])
        .unwrap();
    assert!(fetched.unread.is_empty(), "{fetched:?}");
    assert_eq!(fetched.cards.first().map(|card| &card.vcard), Some(&ada));
}

/// sabre/dav answers a whole report with 500 for one card it cannot convert,
/// and that card's `GET` too: only that card goes unread. A gateway's error is
/// the server being away.
#[test]
fn a_card_that_fails_the_whole_report_costs_only_itself() {
    let dav = Dav::start();
    let grace = vcard("grace", "Grace");
    dav.write("ada.vcf", &vcard("ada", "Ada"));
    dav.write("grace.vcf", &grace);
    dav.fail_card("ada.vcf", 500);
    let mut session = open(&dav.url);
    let hrefs = [dav.card_url("ada.vcf"), dav.card_url("grace.vcf")];

    let fetched = session.fetch(&dav.book(), &hrefs).unwrap();
    assert_eq!(fetched.unread, hrefs[..1]);
    assert_eq!(fetched.cards.len(), 1, "{fetched:?}");
    assert_eq!(fetched.cards.first().map(|card| &card.vcard), Some(&grace));

    for status in [502, 503, 504] {
        dav.fail_card("ada.vcf", status);
        let error = session.fetch(&dav.book(), &hrefs).unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Unreachable, "{status}");
    }
}

/// A 500 to one card's upload or removal is the server failing at that card,
/// which the engine holds back alone; a gateway's error is an outage.
#[test]
fn a_500_to_a_write_is_told_from_a_server_that_is_away() {
    let dav = Dav::start();
    let mut session = open(&dav.url);
    let href = dav.card_url("ada.vcf");
    for (status, alone) in [(500, true), (502, false), (503, false), (504, false)] {
        dav.fail_card("ada.vcf", status);
        let put = session
            .put(&href, &vcard("ada", "Ada"), &Condition::Create)
            .unwrap_err();
        let delete = session.delete(&href, "\"1\"").unwrap_err();
        for error in [put, delete] {
            assert_eq!(error.kind, RemoteErrorKind::Unreachable, "{status}");
            assert_eq!(error.is_put_off(), alone, "{status}");
        }
    }
}

#[test]
fn cards_after_any_number_that_fail_are_still_read() {
    let dav = Dav::start();
    dav.without_multiget();
    let hrefs: Vec<String> = (0..12)
        .map(|n| {
            let name = format!("c{n}.vcf");
            dav.write(&name, &vcard(&format!("c{n}"), "Ada"));
            dav.card_url(&name)
        })
        .collect();
    for n in 0..10 {
        dav.break_card(&format!("c{n}.vcf"));
    }
    let mut session = open(&dav.url);

    let fetched = session.fetch(&dav.book(), &hrefs).unwrap();
    assert_eq!(fetched.cards.len(), 2, "{fetched:?}");
    assert_eq!(fetched.unread, hrefs[..10]);
}

/// A control character is no XML, so a report holding such a card cannot be
/// read at all.
#[test]
fn a_card_that_spoils_a_report_does_not_hold_back_the_others() {
    let dav = Dav::start();
    let odd = vcard("ada", "Ada\u{b}");
    let bob = vcard("bob", "Bob");
    dav.write("ada.vcf", &odd);
    dav.write("bob.vcf", &bob);
    let mut session = open(&dav.url);

    let fetched = session
        .fetch(
            &dav.book(),
            &[dav.card_url("ada.vcf"), dav.card_url("bob.vcf")],
        )
        .unwrap();
    let cards: Vec<&str> = fetched
        .cards
        .iter()
        .map(|card| card.vcard.as_str())
        .collect();
    assert_eq!(cards, [odd.as_str(), bob.as_str()]);
    assert!(fetched.unread.is_empty(), "{fetched:?}");
}

#[test]
fn a_token_the_server_does_not_know_starts_over() {
    // Refused with 403, and with 412 by Xandikos.
    for xandikos in [false, true] {
        let dav = Dav::start();
        if xandikos {
            dav.like_xandikos();
        }
        dav.write("ada.vcf", &vcard("ada", "Ada"));
        let mut session = open(&dav.url);
        let state = BookState {
            ctag: None,
            sync_token: Some("stale".to_owned()),
        };
        let changes = session.changes(&dav.book(), &state).unwrap();
        let BookChanges::Full { state, entries } = &changes else {
            panic!("{changes:?}");
        };
        assert_eq!(entries.len(), 1);
        assert!(
            state
                .sync_token
                .as_deref()
                .is_some_and(|token| token != "stale")
        );
    }
}

#[test]
fn a_truncated_answer_is_followed_to_its_end() {
    let dav = Dav::start();
    for index in 0..5 {
        dav.write(&format!("c{index}.vcf"), &vcard(&format!("c{index}"), "C"));
    }
    dav.page_of(2);
    let mut session = open(&dav.url);
    let book = dav.book();

    let first = session.changes(&book, &BookState::default()).unwrap();
    assert_eq!(hrefs(&first).len(), 5, "every page, merged");
    let state = state_of(&first);

    dav.write("c0.vcf", &vcard("c0", "C0 again"));
    dav.write("c1.vcf", &vcard("c1", "C1 again"));
    dav.write("c2.vcf", &vcard("c2", "C2 again"));
    let changes = session.changes(&book, &state).unwrap();
    assert_eq!(hrefs(&changes).len(), 3);
}

#[test]
fn a_server_without_sync_collection_is_served_by_its_change_tag() {
    let dav = Dav::start();
    dav.without_sync_collection();
    let ada_etag = dav.write("ada.vcf", &vcard("ada", "Ada"));
    let mut session = open(&dav.url);
    let book = dav.book();

    let first = session.changes(&book, &BookState::default()).unwrap();
    let BookChanges::Full { state, entries } = &first else {
        panic!("{first:?}");
    };
    assert!(state.ctag.is_some());
    assert_eq!(state.sync_token, None);
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].etag, ada_etag);

    dav.clear_log();
    assert_eq!(
        session.changes(&book, state).unwrap(),
        BookChanges::Unchanged
    );
    assert_eq!(
        dav.log(),
        ["PROPFIND /dav/books/ada/main/"],
        "the change tag alone says nothing changed"
    );

    let edited = dav.write("ada.vcf", &vcard("ada", "Ada King"));
    dav.write("grace.vcf", &vcard("grace", "Grace"));
    let second = session.changes(&book, state).unwrap();
    let BookChanges::Full {
        state: next,
        entries,
    } = &second
    else {
        panic!("a changed tag lists every card again: {second:?}");
    };
    assert_ne!(next.ctag, state.ctag);
    assert_eq!(entries.len(), 2);
    assert!(entries.iter().any(|entry| entry.etag == edited));
}

#[test]
fn cards_are_read_one_by_one_from_a_server_without_multiget() {
    let dav = Dav::start();
    let etag = dav.write("ada.vcf", &vcard("ada", "Ada"));
    dav.without_multiget();
    let mut session = open(&dav.url);
    let cards = session
        .fetch(
            &dav.book(),
            &[dav.card_url("ada.vcf"), dav.card_url("no.vcf")],
        )
        .unwrap()
        .cards;
    assert_eq!(cards.len(), 1);
    assert_eq!(cards[0].etag, etag);
    assert_eq!(cards[0].vcard, vcard("ada", "Ada"));
    assert!(dav.log().iter().any(|line| line.starts_with("GET ")));
}

#[test]
fn an_edit_is_uploaded_only_to_the_version_it_was_made_from() {
    let dav = Dav::start();
    let mut session = open(&dav.url);
    let book = dav.book();
    let href = dav.card_url("ada.vcf");
    let first = vcard("ada", "Ada");

    // A new card goes only where there is none.
    let Stored::Saved {
        href: None,
        etag: Some(created),
    } = session.put(&href, &first, &Condition::Create).unwrap()
    else {
        panic!("a new card is saved, with its entity tag");
    };
    assert_eq!(dav.card("ada.vcf"), Some((created.clone(), first.clone())));
    assert_eq!(
        session.put(&href, "other", &Condition::Create).unwrap(),
        Stored::Conflict { href: None },
        "a card made elsewhere meanwhile is not overwritten"
    );
    assert_eq!(dav.card("ada.vcf").unwrap().1, first);

    // An edit goes to the version it was made from.
    let second = vcard("ada", "Ada King");
    let Stored::Saved {
        href: None,
        etag: Some(edited),
    } = session
        .put(&href, &second, &Condition::Match(created.clone()))
        .unwrap()
    else {
        panic!("an edit is saved");
    };
    assert_ne!(edited, created);
    assert_eq!(dav.card("ada.vcf"), Some((edited.clone(), second.clone())));

    // Somebody else edited the card since: 412 is a conflict, and reading the
    // card again gives their version.
    let theirs = vcard("ada", "Countess of Lovelace");
    let their_etag = dav.write("ada.vcf", &theirs);
    assert_eq!(
        session
            .put(
                &href,
                &vcard("ada", "Mine"),
                &Condition::Match(edited.clone())
            )
            .unwrap(),
        Stored::Conflict { href: None }
    );
    assert_eq!(
        dav.card("ada.vcf").unwrap().1,
        theirs,
        "the server is unchanged"
    );
    let again = session
        .fetch(&book, std::slice::from_ref(&href))
        .unwrap()
        .cards;
    assert_eq!(again.len(), 1);
    assert_eq!(again[0].etag, their_etag);
    assert_eq!(again[0].vcard, theirs);

    // A card that was removed meanwhile is a conflict too.
    dav.remove("ada.vcf");
    assert_eq!(
        session
            .put(&href, &second, &Condition::Match(their_etag))
            .unwrap(),
        Stored::Conflict { href: None }
    );
    assert!(dav.card("ada.vcf").is_none());
}

#[test]
fn a_server_that_does_not_say_the_new_entity_tag_is_not_held_to_one() {
    let dav = Dav::start();
    dav.silent_puts();
    let mut session = open(&dav.url);
    let href = dav.card_url("ada.vcf");
    assert_eq!(
        session
            .put(&href, &vcard("ada", "Ada"), &Condition::Create)
            .unwrap(),
        Stored::Saved {
            href: None,
            etag: None
        }
    );
    // The engine reads the card again and has the tag; an empty one (a
    // server that never says) still lets an edit through.
    assert_eq!(
        session
            .put(
                &href,
                &vcard("ada", "Ada King"),
                &Condition::Match(String::new())
            )
            .unwrap(),
        Stored::Saved {
            href: None,
            etag: None
        }
    );
    assert_eq!(dav.card("ada.vcf").unwrap().1, vcard("ada", "Ada King"));
}

#[test]
fn a_card_is_removed_only_if_it_is_the_version_the_engine_knows() {
    let dav = Dav::start();
    let mut session = open(&dav.url);
    let first = dav.write("ada.vcf", &vcard("ada", "Ada"));
    let href = dav.card_url("ada.vcf");
    let second = dav.write("ada.vcf", &vcard("ada", "Ada King"));

    assert_eq!(session.delete(&href, &first).unwrap(), Removed::Conflict);
    assert!(dav.card("ada.vcf").is_some());
    assert_eq!(session.delete(&href, &second).unwrap(), Removed::Removed);
    assert!(dav.card("ada.vcf").is_none());
    assert_eq!(session.delete(&href, &second).unwrap(), Removed::Missing);
}

#[test]
fn the_login_is_what_the_server_checks() {
    let dav = Dav::start();
    // `ada:app password`, as HTTP Basic.
    dav.require_authorization("Basic YWRhOmFwcCBwYXNzd29yZA==");
    assert_eq!(open(&dav.url).address_books().unwrap().len(), 1);

    let mut wrong = CardDavConnector::plain_http()
        .connect(
            &dav.url,
            &Login {
                username: "ada",
                credential: Credential::Password("guess"),
            },
        )
        .unwrap();
    let error = wrong.address_books().unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Rejected);
}

#[test]
fn a_digest_challenge_is_answered_with_md5_or_sha_256() {
    for algorithm in ["MD5", "SHA-256"] {
        let dav = Dav::start();
        dav.require_digest(algorithm);
        let mut session = open(&dav.url);
        assert_eq!(session.address_books().unwrap().len(), 1, "{algorithm}");
        // Basic went first, the server asked for Digest, and Digest is what
        // every request after the first one used.
        let schemes = dav.schemes();
        assert_eq!(schemes.first().map(String::as_str), Some("Basic"));
        assert!(schemes.len() > 2, "{schemes:?}");
        assert!(schemes[1..].iter().all(|scheme| scheme == "Digest"));
        // The nonce counts rise by one per request.
        let counts = dav.digest_counts();
        assert!(counts.len() > 1, "{counts:?}");
        assert!(
            counts.windows(2).all(|pair| pair[1] == pair[0] + 1),
            "{counts:?}"
        );
    }
}

#[test]
fn a_stale_digest_nonce_is_replaced_and_the_request_repeated() {
    let dav = Dav::start();
    dav.require_digest("SHA-256");
    let mut session = open(&dav.url);
    assert_eq!(session.address_books().unwrap().len(), 1);
    dav.expire_digest_nonce();
    assert_eq!(session.address_books().unwrap().len(), 1);
    // The fresh nonce starts its count over.
    assert_eq!(dav.digest_counts().first(), Some(&1));
}

#[test]
fn a_wrong_password_is_refused_under_digest_and_ntlm() {
    for ntlm in [false, true] {
        let dav = Dav::start();
        if ntlm {
            dav.require_ntlm();
        } else {
            dav.require_digest("MD5");
        }
        let mut wrong = CardDavConnector::plain_http()
            .connect(
                &dav.url,
                &Login {
                    username: if ntlm { "Domain\\User" } else { "ada" },
                    credential: Credential::Password("guess"),
                },
            )
            .unwrap();
        let error = wrong.address_books().unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Rejected, "ntlm: {ntlm}");
    }
}

#[test]
fn an_ntlm_challenge_runs_the_three_messages_on_one_connection() {
    let dav = Dav::start();
    dav.require_ntlm();
    let login = Login {
        username: "Domain\\User",
        credential: Credential::Password("Password"),
    };
    let mut session = CardDavConnector::plain_http()
        .connect(&dav.url, &login)
        .unwrap();
    assert_eq!(session.address_books().unwrap().len(), 1);
    let href = dav.card_url("ada.vcf");
    let etag = dav.write("ada.vcf", &vcard("ada", "Ada King"));
    assert!(dav.card("ada.vcf").is_some_and(|(tag, _)| tag == etag));
    let cards = session.fetch(&dav.book(), &[href]).unwrap().cards;
    assert_eq!(cards.len(), 1);
    // Basic went first; NTLM's two messages follow each request after the
    // server asked for it, the second one only on the connection the server
    // was challenging (the fake refuses it anywhere else).
    let schemes = dav.schemes();
    assert_eq!(schemes.first().map(String::as_str), Some("Basic"));
    assert!(
        schemes[1..].iter().all(|scheme| scheme == "NTLM"),
        "{schemes:?}"
    );
    assert!(schemes.len() >= 4 && schemes.len() % 2 == 1, "{schemes:?}");
}

#[test]
fn a_credential_is_never_sent_over_a_plain_connection() {
    let dav = Dav::start();
    let https_only = CardDavConnector::new(Network::new());
    let error = https_only.connect(&dav.url, &login()).err().unwrap();
    assert_eq!(error.kind, RemoteErrorKind::Unsupported);

    let token = Login {
        username: "ada",
        credential: Credential::Bearer("ya29.token"),
    };
    let error = CardDavConnector::plain_http()
        .connect(&dav.url, &token)
        .err()
        .unwrap();
    assert_eq!(error.kind, RemoteErrorKind::Unsupported);

    let error = CardDavConnector::plain_http()
        .connect("ftp://example.com/", &login())
        .err()
        .unwrap();
    assert_eq!(error.kind, RemoteErrorKind::Protocol);
    assert!(dav.log().is_empty(), "nothing was sent: {:?}", dav.log());
}

#[test]
fn a_redirect_to_another_host_is_not_followed() {
    let dav = Dav::start();
    let port = dav.url.rsplit(':').next().unwrap();
    // Keep the scheme, port and loopback destination. Only the host changes.
    dav.redirect_well_known_to(format!("http://localhost:{port}/dav/"));
    let error = open(&format!("{}/.well-known/carddav", dav.url))
        .address_books()
        .unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Protocol);
    assert!(
        error.message.contains("only the server"),
        "{}",
        error.message
    );
    assert_eq!(dav.log(), ["PROPFIND /.well-known/carddav"]);
    assert_eq!(dav.schemes(), ["Basic"]);
}

#[test]
fn cards_come_back_with_the_line_endings_of_a_vcard() {
    use crate::session::crlf;

    assert_eq!(crlf("A\nB\r\nC\n"), "A\r\nB\r\nC\r\n");
    assert_eq!(crlf("A"), "A");
    assert_eq!(crlf(""), "");
}
